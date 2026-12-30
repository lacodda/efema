//! Creating an object on a share so that no two writers both do.
//!
//! What orders a stream is that its next place is taken once. A share takes
//! a place by moving a filled folder onto a free name, and a server whose
//! move is a file system's rename lets one writer through whatever happens
//! at once. Others look whether the name is free, and move a moment later -
//! over whatever came there in between: Nextcloud clears the name first,
//! ownCloud Infinite Scale replaces it, and two writers are both told that
//! they have it. So a writer first makes sure that no one else is moving.
//!
//! What those servers do in one step too is make a folder, and take one
//! away: of many `MKCOL`s of a name one makes it, and of many `MOVE`s of one
//! folder one finds it. From those two:
//!
//! 1. A writer fills its folder where no one looks, and opens a *claim* on
//!    the key: `MKCOL` of the claim's own name. One writer holds a claim, and
//!    the name is never free again.
//! 2. It moves its folder into the claim, looks that no later claim on the
//!    key is open, and moves the folder from there to the key.
//! 3. Everyone else waits for the key to be taken. If it is not for a while -
//!    the holder went away, or slept - one of them opens the next claim, and
//!    before anything else moves out of reach whatever is in the earlier
//!    ones.
//!
//! So a move to the key never meets another one under way: a holder whose
//! folder was in its claim before the next one was opened has had it taken
//! from there, and its move finds nothing to move - or was done before that,
//! and the key is taken. One that came to its claim later sees the next one,
//! and does not move. The waiting decides how soon a writer that went away
//! is passed, and nothing about who has the key.
//!
//! A server that lets two make one folder - rclone says "created" of one
//! that is there - is one that locks both names of a move, and there the
//! move alone decides.

use std::time::Duration;

use efema_proto::wire::ProblemCode;
use reqwest::StatusCode;
use tokio::time::Instant;

use super::{Share, pause, random_name};
use crate::store::layout;
use crate::store::{Created, Store};
use crate::transport::TransportError;

/// How long the first claim on a key is left to its holder, who has four
/// small requests to make. Each next one gets twice as long, up to
/// [`MOST_DOUBLINGS`]: on a share slower than this someone still gets there.
pub(super) const PATIENCE: Duration = Duration::from_secs(5);

const MOST_DOUBLINGS: u32 = 4;

/// How many times a writer whose claim was passed starts over.
const STARTS: usize = 8;

/// What came of one try to put a filled folder under a key.
pub(super) enum Placed {
    Made,
    /// Another writer has the key.
    Taken,
    /// The claim was passed, and the folder is no longer this writer's to
    /// place.
    Passed,
}

impl Share {
    /// Creates `key` with `body` if no one has it, one writer at a time.
    pub(super) async fn create_claimed(&self, key: &str, body: Vec<u8>) -> Result<Created, TransportError> {
        for _ in 0..STARTS {
            let (name, filled) = self.fill(body.clone()).await?;
            match self.place_claimed(&name, &filled, key).await? {
                Placed::Made => return Ok(Created::Made),
                Placed::Taken => return Ok(Created::Taken),
                Placed::Passed => {}
            }
        }
        Err(self.refusal(
            ProblemCode::RateLimited,
            format!("other writers passed this one {STARTS} times on its way to {key}"),
        ))
    }

    /// Puts the collection `filled`, called `name`, under `key`, or throws it
    /// away. After an error it is left where it was: the request that failed
    /// may still be under way, and a server empties a folder it deletes
    /// before it takes it off - one moved meanwhile would arrive with nothing
    /// in it.
    async fn place_claimed(&self, name: &str, filled: &str, key: &str) -> Result<Placed, TransportError> {
        let Some(number) = self.claim(key).await? else {
            self.discard(filled).await;
            return Ok(Placed::Taken);
        };
        for earlier in 0..number {
            self.clear(&layout::claim(key, earlier)).await?;
        }
        let inside = format!("{}/{name}", layout::claim(key, number));
        let moved = self.shift(filled, &inside).await?;
        if !moved.status.is_success() {
            return Err(self.write_refused(&moved).await);
        }
        // Asked once the folder is inside: whoever opens the next claim after
        // this finds it there.
        if self.holds(&layout::claim(key, number + 1)).await? {
            self.discard(&inside).await;
            return Ok(Placed::Passed);
        }
        let placed = self.place(&inside, key).await?;
        if matches!(placed, Placed::Taken) {
            self.discard(&inside).await;
        }
        Ok(placed)
    }

    /// Opens a claim on `key`, and says its number; `None` when the key is
    /// taken.
    async fn claim(&self, key: &str) -> Result<Option<u32>, TransportError> {
        let mut number = 0;
        while !self.open(&layout::claim(key, number)).await? {
            let left_at = Instant::now();
            let mut attempt = 0;
            let next = number + 1;
            loop {
                if self.holds(key).await? {
                    return Ok(None);
                }
                if self.holds(&layout::claim(key, next)).await? {
                    break;
                }
                let patience = self.patience * (1 << number.min(MOST_DOUBLINGS));
                if left_at.elapsed() >= patience {
                    break;
                }
                attempt += 1;
                tokio::time::sleep(pause(attempt).min(patience)).await;
            }
            number = next;
        }
        Ok(Some(number))
    }

    /// Makes the claim `name`: whether this writer did.
    async fn open(&self, name: &str) -> Result<bool, TransportError> {
        for _ in 0..2 {
            let answer = self.send("MKCOL", &self.collection(name), &[], None).await?;
            match answer.status {
                StatusCode::CREATED => return Ok(true),
                StatusCode::METHOD_NOT_ALLOWED => return Ok(false),
                StatusCode::CONFLICT => self.make(layout::CLAIMS).await?,
                _ if self.holds(name).await? => return Ok(false),
                _ => return Err(self.write_refused(&answer).await),
            }
        }
        Err(self.not_protocol(format!("{} is made, and the share says it is not there", layout::CLAIMS)))
    }

    /// Moves whatever is in `claim` where no one can place it from.
    async fn clear(&self, claim: &str) -> Result<(), TransportError> {
        for filled in self.list(&format!("{claim}/"), None, None).await? {
            let away = format!("{}/{}", layout::TEMP, random_name()?);
            let answer = self.shift(&filled, &away).await?;
            // Refused, and gone: its holder placed it, or threw it away.
            // Moved first and deleted then, for the reason a holder does not
            // delete what may still be moving.
            if !answer.status.is_success() && self.holds(&filled).await? {
                return Err(self.write_refused(&answer).await);
            }
            self.discard(&away).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use axum::extract::Request;
    use axum::http::StatusCode as Status;
    use tokio::sync::{Barrier, Notify};

    use super::*;
    use crate::http::Http;

    const KEY: &str = "notes/0/b/9";

    /// Whether a request - `MOVE from to`, `PUT at` - is one that is meant.
    type Asked = fn(&str) -> bool;

    /// A share whose `MOVE` looks whether the name is free, and moves a
    /// moment later over whatever came there in between - as Nextcloud and
    /// ownCloud Infinite Scale do - and whose other methods do in one step
    /// what they do.
    #[derive(Default)]
    struct Stand {
        /// What is there: a file's body, or `None` for a folder.
        things: Mutex<BTreeMap<String, Option<Vec<u8>>>>,
        asked: Mutex<Vec<String>>,
        stops: Mutex<Vec<Arc<Stop>>>,
        /// Which requests are never answered, their connection torn.
        torn: Mutex<Option<Asked>>,
        /// Which requests are answered with a fault, nothing done.
        faulty: Mutex<Option<Asked>>,
        /// What a file with no folder to go in is answered, `404` if not said.
        nowhere: Mutex<Option<Status>>,
        /// How long a move takes between the look and the move.
        gap: Duration,
    }

    /// Where a request is held.
    #[derive(Clone, Copy, PartialEq)]
    enum At {
        /// Before the server has looked at anything.
        Arrival,
        /// Between a move's look and the move.
        Middle,
    }

    /// Holds the first request that reads `what` until told to go on.
    struct Stop {
        at: At,
        what: Box<dyn Fn(&str) -> bool + Send + Sync>,
        reached: Notify,
        go: Notify,
    }

    impl Stop {
        /// Waits for the request. A test that never sees it fails.
        async fn reached(&self) {
            tokio::time::timeout(ENOUGH, self.reached.notified()).await.expect("the request that is waited for");
        }
    }

    /// Waits until `so`. A test where it never is fails.
    async fn until(so: impl Fn() -> bool) {
        let began = Instant::now();
        while !so() {
            assert!(began.elapsed() < ENOUGH, "it does not come to that");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    impl Stand {
        async fn start(gap: Duration) -> (Arc<Self>, String) {
            let stand = Arc::new(Self { gap, ..Self::default() });
            for folder in ["", ".efema-claims", ".efema-temp", "notes", "notes/0", "notes/0/b"] {
                stand.things.lock().unwrap().insert(folder.to_string(), None);
            }
            let answering = stand.clone();
            let app = axum::Router::new().fallback(move |request: Request| {
                let stand = answering.clone();
                let torn = stand.torn.lock().unwrap().is_some_and(|torn| torn(&Self::what(&request)));
                // Done to the end whether or not anyone waits for it, as a
                // server does.
                let answer = tokio::spawn(async move { stand.answer(request).await });
                async move {
                    if torn {
                        // Takes the connection down, and says nothing.
                        std::panic::resume_unwind(Box::new("torn"));
                    }
                    answer.await.unwrap()
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await });
            (stand, format!("http://{addr}/dav"))
        }

        fn stop(&self, at: At, what: impl Fn(&str) -> bool + Send + Sync + 'static) -> Arc<Stop> {
            let stop = Arc::new(Stop { at, what: Box::new(what), reached: Notify::new(), go: Notify::new() });
            self.stops.lock().unwrap().push(stop.clone());
            stop
        }

        async fn stopped(&self, at: At, what: &str) {
            let stop = {
                let mut stops = self.stops.lock().unwrap();
                let found = stops.iter().position(|stop| stop.at == at && (stop.what)(what));
                found.map(|found| stops.remove(found))
            };
            if let Some(stop) = stop {
                stop.reached.notify_one();
                stop.go.notified().await;
            }
        }

        fn has(&self, path: &str) -> bool {
            self.things.lock().unwrap().contains_key(path)
        }

        /// The object under `key`, as text.
        fn object(&self, key: &str) -> Option<String> {
            let things = self.things.lock().unwrap();
            things.get(&format!("{key}/body")).map(|body| String::from_utf8(body.clone().unwrap()).unwrap())
        }

        fn asked(&self, what: impl Fn(&str) -> bool) -> usize {
            self.asked.lock().unwrap().iter().filter(|asked| what(asked)).count()
        }

        fn path(url: &str) -> String {
            url.split_once("/dav").unwrap().1.trim_matches('/').to_string()
        }

        fn destination(request: &Request) -> Option<String> {
            request.headers().get("destination").map(|to| Self::path(to.to_str().unwrap()))
        }

        /// `MOVE from to`, `PUT at`.
        fn what(request: &Request) -> String {
            let at = Self::path(request.uri().path());
            let to = Self::destination(request).unwrap_or_default();
            format!("{} {at} {to}", request.method()).trim_end().to_string()
        }

        async fn answer(&self, request: Request) -> (Status, String) {
            let method = request.method().to_string();
            let at = Self::path(request.uri().path());
            let to = Self::destination(&request);
            let deep = request.headers().get("depth").is_some_and(|depth| depth == "1");
            let what = Self::what(&request);
            self.asked.lock().unwrap().push(what.clone());
            if self.faulty.lock().unwrap().is_some_and(|faulty| faulty(&what)) {
                return (Status::INTERNAL_SERVER_ERROR, String::new());
            }
            self.stopped(At::Arrival, &what).await;
            let body = axum::body::to_bytes(request.into_body(), usize::MAX).await.unwrap().to_vec();

            let up = |path: &str| path.rsplit_once('/').map_or(String::new(), |(up, _)| up.to_string());
            let say = |status: Status| (status, String::new());
            if method == "MOVE" {
                let to = to.unwrap();
                if !self.has(&at) {
                    return say(Status::NOT_FOUND);
                }
                if self.has(&to) {
                    return say(Status::PRECONDITION_FAILED);
                }
                if !self.has(&up(&to)) {
                    return say(Status::CONFLICT);
                }
                self.stopped(At::Middle, &what).await;
                tokio::time::sleep(self.gap).await;
                let mut things = self.things.lock().unwrap();
                if !things.contains_key(&at) {
                    return say(Status::FORBIDDEN);
                }
                let under = |path: &str, top: &str| path == top || path.starts_with(&format!("{top}/"));
                things.retain(|path, _| !under(path, &to));
                let moving: Vec<String> = things.keys().filter(|path| under(path, &at)).cloned().collect();
                for from in moving {
                    let thing = things.remove(&from).unwrap();
                    things.insert(format!("{to}{}", &from[at.len()..]), thing);
                }
                return say(Status::CREATED);
            }
            let mut things = self.things.lock().unwrap();
            let there = things.contains_key(&at);
            match method.as_str() {
                "MKCOL" if there => say(Status::METHOD_NOT_ALLOWED),
                "MKCOL" if !things.contains_key(&up(&at)) => say(Status::CONFLICT),
                "PUT" if !things.contains_key(&up(&at)) => {
                    say(self.nowhere.lock().unwrap().unwrap_or(Status::NOT_FOUND))
                }
                "MKCOL" | "PUT" => {
                    things.insert(at, (method == "PUT").then_some(body));
                    say(Status::CREATED)
                }
                _ if !there => say(Status::NOT_FOUND),
                "GET" => (Status::OK, String::from_utf8(things[&at].clone().unwrap()).unwrap()),
                "DELETE" => {
                    things.retain(|path, _| path != &at && !path.starts_with(&format!("{at}/")));
                    say(Status::NO_CONTENT)
                }
                "PROPFIND" => {
                    let inside = things.keys().filter(|path| deep && up(path) == at && !path.is_empty());
                    let hrefs = std::iter::once(&at).chain(inside);
                    let listed = hrefs.map(|path| format!("<response><href>/dav/{path}/</href></response>"));
                    (Status::MULTI_STATUS, listed.collect())
                }
                other => panic!("{other} is not asked of a share"),
            }
        }
    }

    /// The share at `base`, as one device reaches it.
    fn share(base: &str, patience: Duration) -> Share {
        Share {
            base: base.to_string(),
            user: "me".into(),
            password: "pw".into(),
            http: Http::new(|client| client).unwrap(),
            patience,
        }
    }

    fn made(created: Result<Created, TransportError>) -> bool {
        matches!(created.unwrap(), Created::Made)
    }

    /// A move onto the key, from anywhere.
    fn placing(asked: &str) -> bool {
        asked.starts_with("MOVE ") && asked.ends_with(&format!(" {KEY}"))
    }

    const LONG: Duration = Duration::from_secs(600);
    const ENOUGH: Duration = Duration::from_secs(10);
    const SHORT: Duration = Duration::from_millis(100);

    /// The stand is what it says it is: without the claims, both writers
    /// are told they have the key, and one of them does not.
    #[tokio::test]
    async fn on_such_a_share_the_move_alone_lets_two_have_one_key() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let stop = stand.stop(At::Middle, placing);
        let slow = tokio::spawn({
            let share = share(&base, LONG);
            async move { share.create_bare(KEY, b"slow".to_vec()).await }
        });
        stop.reached().await;
        assert!(made(share(&base, LONG).create_bare(KEY, b"quick".to_vec()).await));
        assert_eq!(stand.object(KEY).as_deref(), Some("quick"));
        stop.go.notify_one();
        assert!(made(slow.await.unwrap()));
        assert_eq!(stand.object(KEY).as_deref(), Some("slow"), "the quick one's object was written over");
        // One after the other it refuses, and that is all a probe sees.
        assert!(!made(share(&base, LONG).create_bare(KEY, b"late".to_vec()).await));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn of_writers_at_once_one_has_the_key_and_its_object_is_there() {
        let (stand, base) = Stand::start(Duration::from_millis(5)).await;
        for round in 0..8 {
            let key = format!("notes/0/b/{round}");
            let barrier = Arc::new(Barrier::new(6));
            let writers: Vec<_> = (0..6)
                .map(|writer| {
                    let (share, key, barrier) = (share(&base, LONG), key.clone(), barrier.clone());
                    tokio::spawn(async move {
                        barrier.wait().await;
                        made(share.create(&key, format!("writer {writer}").into_bytes(), None).await)
                    })
                })
                .collect();
            let mut won = Vec::new();
            for (writer, task) in writers.into_iter().enumerate() {
                if task.await.unwrap() {
                    won.push(format!("writer {writer}"));
                }
            }
            assert_eq!(won.len(), 1, "round {round}");
            assert_eq!(stand.object(&key), Some(won.remove(0)));
        }
        // What the others filled is gone.
        let things = stand.things.lock().unwrap();
        let left: Vec<&String> = things.keys().filter(|path| path.starts_with(".efema-temp/")).collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[tokio::test]
    async fn a_writer_alone_waits_for_no_one_and_asks_six_things() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        assert!(made(share(&base, LONG).create(KEY, b"alone".to_vec(), None).await));
        let asked: Vec<String> =
            stand.asked.lock().unwrap().iter().map(|asked| asked.split(' ').next().unwrap().to_string()).collect();
        assert_eq!(asked, ["MKCOL", "PUT", "MKCOL", "MOVE", "PROPFIND", "MOVE"]);
    }

    #[tokio::test]
    async fn a_writer_that_went_away_with_a_claim_is_passed_after_a_while() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let gone = share(&base, LONG);
        assert_eq!(gone.claim(KEY).await.unwrap(), Some(0));
        let began = Instant::now();
        assert!(made(share(&base, SHORT).create(KEY, b"here".to_vec(), None).await));
        assert!(began.elapsed() >= SHORT, "passed after {:?}", began.elapsed());
        assert_eq!(stand.object(KEY).as_deref(), Some("here"));

        // One after another, each left twice as long as the one before.
        let key = "notes/0/b/7";
        assert_eq!(gone.claim(key).await.unwrap(), Some(0));
        assert_eq!(share(&base, SHORT).claim(key).await.unwrap(), Some(1));
        let began = Instant::now();
        assert_eq!(share(&base, SHORT).claim(key).await.unwrap(), Some(2));
        let waited = began.elapsed();
        assert!(waited >= 2 * SHORT && waited < 30 * SHORT, "passed the second after {waited:?}");
    }

    /// A holder's move, asked for before it was passed, that the server
    /// takes up after: not begun yet, or between its look and the move.
    #[tokio::test]
    async fn the_move_of_a_holder_that_was_passed_finds_nothing_to_move() {
        for at in [At::Arrival, At::Middle] {
            let (stand, base) = Stand::start(Duration::ZERO).await;
            let stop = stand.stop(at, placing);
            let passed = tokio::spawn({
                let share = share(&base, LONG);
                async move { share.create(KEY, b"passed".to_vec(), None).await }
            });
            stop.reached().await;
            assert!(made(share(&base, SHORT).create(KEY, b"next".to_vec(), None).await));
            stop.go.notify_one();
            assert!(!made(passed.await.unwrap()));
            assert_eq!(stand.object(KEY).as_deref(), Some("next"));
        }
    }

    /// A holder that comes to its claim when the next one is open - it slept
    /// in between - sees it, and does not move: its folder came too late to
    /// be taken out of its reach.
    #[tokio::test]
    async fn a_holder_that_finds_the_next_claim_open_does_not_move() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let arrives = stand.stop(At::Arrival, |asked| asked.starts_with("MOVE .efema-temp/"));
        let late = tokio::spawn({
            let share = share(&base, LONG);
            async move { share.create(KEY, b"late".to_vec(), None).await }
        });
        arrives.reached().await;
        let moves = stand.stop(At::Middle, placing);
        let next = tokio::spawn({
            let share = share(&base, SHORT);
            async move { share.create(KEY, b"next".to_vec(), None).await }
        });
        moves.reached().await;
        // The next holder is between its look and its move: now the late one.
        let inside = stand.asked(|asked| asked.starts_with("PROPFIND"));
        arrives.go.notify_one();
        until(|| stand.asked(|asked| asked.starts_with("PROPFIND")) >= inside + 4).await;
        assert_eq!(stand.asked(placing), 1, "the late one moved as well");
        moves.go.notify_one();
        assert!(made(next.await.unwrap()));
        assert!(!made(late.await.unwrap()));
        assert_eq!(stand.object(KEY).as_deref(), Some("next"));
    }

    /// A share that cannot say whether the next claim is open has not said
    /// that it is not.
    #[tokio::test]
    async fn a_holder_that_is_not_told_whether_it_was_passed_does_not_move() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        *stand.faulty.lock().unwrap() = Some(|asked| asked.starts_with("PROPFIND .efema-claims/"));
        let failed = share(&base, LONG).create(KEY, b"x".to_vec(), None).await.map(|_| ()).unwrap_err();
        assert_eq!(failed.code(), Some(&ProblemCode::Internal), "{failed}");
        assert_eq!(stand.asked(placing), 0);
    }

    /// Servers say it their own way that a file has no folder to go in: `409`
    /// by the book, `404` from Nextcloud, `500` from ownCloud Infinite Scale
    /// when the file is empty.
    #[tokio::test]
    async fn a_file_with_no_folder_to_go_in_gets_one() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        for nowhere in [Status::CONFLICT, Status::NOT_FOUND, Status::INTERNAL_SERVER_ERROR] {
            *stand.nowhere.lock().unwrap() = Some(nowhere);
            let key = format!("notes/0/o/{}/1", nowhere.as_u16());
            share(&base, LONG).put(&key, Vec::new()).await.unwrap();
            assert!(stand.has(&key), "{nowhere}");
        }
        // A fault with the folder there is a fault, and asked about once.
        *stand.faulty.lock().unwrap() = Some(|asked| asked.starts_with("PUT "));
        let puts = stand.asked(|asked| asked.starts_with("PUT "));
        let failed = share(&base, LONG).put("notes/0/o/500/2", Vec::new()).await.unwrap_err();
        assert_eq!(failed.code(), Some(&ProblemCode::Internal), "{failed}");
        assert_eq!(stand.asked(|asked| asked.starts_with("PUT ")), puts + 1);
    }

    /// Passed by one that then went away itself, a holder starts over.
    #[tokio::test]
    async fn a_holder_that_was_passed_starts_over_when_no_one_has_the_key() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let stop = stand.stop(At::Arrival, placing);
        let passed = tokio::spawn({
            let share = share(&base, SHORT);
            async move { share.create(KEY, b"passed".to_vec(), None).await }
        });
        stop.reached().await;
        let gone = share(&base, SHORT);
        assert_eq!(gone.claim(KEY).await.unwrap(), Some(1));
        gone.clear(&layout::claim(KEY, 0)).await.unwrap();
        stop.go.notify_one();
        assert!(made(passed.await.unwrap()));
        assert_eq!(stand.object(KEY).as_deref(), Some("passed"));
        assert!(stand.has(&layout::claim(KEY, 2)));
    }

    /// After an answer that never came the move may still be under way: the
    /// folder is not deleted from under it.
    #[tokio::test]
    async fn a_folder_that_may_still_be_moving_is_not_deleted() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let stop = stand.stop(At::Middle, placing);
        *stand.torn.lock().unwrap() = Some(placing);
        let torn = share(&base, LONG);
        let failed = torn.create(KEY, b"whole".to_vec(), None).await.map(|_| ()).unwrap_err();
        assert!(matches!(failed, TransportError::Unreachable { .. }), "{failed:?}");
        *stand.torn.lock().unwrap() = None;
        stop.reached().await;
        stop.go.notify_one();
        until(|| stand.has(KEY)).await;
        assert_eq!(stand.object(KEY).as_deref(), Some("whole"));
        assert!(!made(torn.create(KEY, b"whole".to_vec(), None).await), "it landed after all");
    }
}
