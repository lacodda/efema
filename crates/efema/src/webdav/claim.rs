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

use super::{Share, parent, pause, random_name};
use crate::store::Created;
use crate::store::layout::{self, Once};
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
    /// Creates `object` with `body` if no one has, one writer at a time.
    pub(super) async fn create_claimed(&self, object: Once<'_>, body: Vec<u8>) -> Result<Created, TransportError> {
        let key = object.key();
        if let Some(up) = parent(&key) {
            self.ready(up).await?;
        }
        for _ in 0..STARTS {
            let (name, filled) = self.fill(body.clone()).await?;
            match self.place_claimed(&name, &filled, object).await? {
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
    async fn place_claimed(&self, name: &str, filled: &str, object: Once<'_>) -> Result<Placed, TransportError> {
        let Some(number) = self.claim(object).await? else {
            self.discard(filled).await;
            return Ok(Placed::Taken);
        };
        for earlier in 0..number {
            self.clear(&object.claim(earlier)).await?;
        }
        let inside = format!("{}/{name}", object.claim(number));
        let moved = self.shift(filled, &inside).await?;
        if !moved.status.is_success() {
            return Err(self.write_refused(&moved).await);
        }
        // Asked once the folder is inside: whoever opens the next claim after
        // this finds it there.
        if self.holds(&object.claim(number + 1)).await? {
            self.discard(&inside).await;
            return Ok(Placed::Passed);
        }
        let placed = self.place(&inside, &object.key()).await?;
        if matches!(placed, Placed::Taken) {
            self.discard(&inside).await;
        }
        Ok(placed)
    }

    /// Opens a claim on `object`, and says its number; `None` when the object
    /// is there.
    async fn claim(&self, object: Once<'_>) -> Result<Option<u32>, TransportError> {
        let key = object.key();
        let mut number = 0;
        while !self.open(&object.claim(number)).await? {
            let left_at = Instant::now();
            let mut attempt = 0;
            let next = number + 1;
            loop {
                if self.holds(&key).await? {
                    return Ok(None);
                }
                if self.holds(&object.claim(next)).await? {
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
        let up = parent(name).unwrap_or_default();
        for _ in 0..2 {
            let answer = self.send("MKCOL", &self.collection(name), &[], None).await?;
            match answer.status {
                StatusCode::CREATED => return Ok(true),
                StatusCode::METHOD_NOT_ALLOWED => return Ok(false),
                StatusCode::CONFLICT => _ = self.make(up).await?,
                _ if self.holds(name).await? => return Ok(false),
                _ => return Err(self.write_refused(&answer).await),
            }
        }
        Err(self.not_protocol(format!("{up} is made, and the share says it is not there")))
    }

    /// Moves whatever is in `claim` where no one can place it from.
    async fn clear(&self, claim: &str) -> Result<(), TransportError> {
        for filled in self.inside(claim).await? {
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
    use std::sync::Arc;

    use tokio::sync::Barrier;

    use super::super::stand::*;
    use super::*;
    use crate::store::Store;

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
            let object = at(round + 1);
            let barrier = Arc::new(Barrier::new(6));
            let writers: Vec<_> = (0..6)
                .map(|writer| {
                    let (share, barrier) = (share(&base, LONG), barrier.clone());
                    tokio::spawn(async move {
                        barrier.wait().await;
                        made(share.create(object, format!("writer {writer}").into_bytes(), None).await)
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
            assert_eq!(stand.object(&object.key()), Some(won.remove(0)));
        }
        // What the others filled is gone.
        let things = stand.things.lock().unwrap();
        let left: Vec<&String> = things.keys().filter(|path| path.starts_with(".efema-temp/")).collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[tokio::test]
    async fn a_writer_alone_waits_for_no_one_and_asks_six_things() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        assert!(made(share(&base, LONG).create(at(1), b"alone".to_vec(), None).await));
        let asked: Vec<String> =
            stand.asked.lock().unwrap().iter().map(|asked| asked.split(' ').next().unwrap().to_string()).collect();
        assert_eq!(asked, ["MKCOL", "PUT", "MKCOL", "MOVE", "PROPFIND", "MOVE"]);
    }

    #[tokio::test]
    async fn a_writer_that_went_away_with_a_claim_is_passed_after_a_while() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let gone = share(&base, LONG);
        assert_eq!(gone.claim(at(1)).await.unwrap(), Some(0));
        let began = Instant::now();
        assert!(made(share(&base, SHORT).create(at(1), b"here".to_vec(), None).await));
        assert!(began.elapsed() >= SHORT, "passed after {:?}", began.elapsed());
        assert_eq!(stand.object(KEY).as_deref(), Some("here"));

        // One after another, each left twice as long as the one before.
        assert_eq!(gone.claim(at(7)).await.unwrap(), Some(0));
        assert_eq!(share(&base, SHORT).claim(at(7)).await.unwrap(), Some(1));
        let began = Instant::now();
        assert_eq!(share(&base, SHORT).claim(at(7)).await.unwrap(), Some(2));
        let waited = began.elapsed();
        assert!(waited >= 2 * SHORT && waited < 30 * SHORT, "passed the second after {waited:?}");
    }

    /// A holder's move, asked for before it was passed, that the server
    /// takes up after: not begun yet, or between its look and the move.
    #[tokio::test]
    async fn the_move_of_a_holder_that_was_passed_finds_nothing_to_move() {
        for held in [At::Arrival, At::Middle] {
            let (stand, base) = Stand::start(Duration::ZERO).await;
            let stop = stand.stop(held, placing);
            let passed = tokio::spawn({
                let share = share(&base, LONG);
                async move { share.create(at(1), b"passed".to_vec(), None).await }
            });
            stop.reached().await;
            assert!(made(share(&base, SHORT).create(at(1), b"next".to_vec(), None).await));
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
            async move { share.create(at(1), b"late".to_vec(), None).await }
        });
        arrives.reached().await;
        let moves = stand.stop(At::Middle, placing);
        let next = tokio::spawn({
            let share = share(&base, SHORT);
            async move { share.create(at(1), b"next".to_vec(), None).await }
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
        *stand.faulty.lock().unwrap() = Some(|asked| asked.starts_with("PROPFIND ") && asked.contains("/c/"));
        let failed = share(&base, LONG).create(at(1), b"x".to_vec(), None).await.map(|_| ()).unwrap_err();
        assert_eq!(failed.code(), Some(&ProblemCode::Internal), "{failed}");
        assert_eq!(stand.asked(placing), 0);
    }

    /// A writer that waits turns to the next claim as soon as it is open: its
    /// holder is the one to wait for, and not the one before it.
    #[tokio::test]
    async fn a_writer_waits_for_the_newest_holder() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        for number in 0..3 {
            assert!(share(&base, LONG).open(&at(1).claim(number)).await.unwrap());
        }
        let waiting = share(&base, LONG);
        let waiting = tokio::spawn(async move { waiting.create(at(1), b"x".to_vec(), None).await });
        let newest = format!("MKCOL {}", at(1).claim(2));
        until(|| stand.asked(|asked| asked == newest) == 2).await;
        waiting.abort();
    }

    /// Someone had the key after all, while this writer held the claim: what
    /// it filled is not left behind.
    #[tokio::test]
    async fn a_holder_that_finds_the_key_taken_leaves_nothing_in_its_claim() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let stop = stand.stop(At::Arrival, placing);
        let late = tokio::spawn({
            let share = share(&base, LONG);
            async move { share.create(at(1), b"late".to_vec(), None).await }
        });
        stop.reached().await;
        assert!(made(share(&base, LONG).create_bare(KEY, b"there".to_vec()).await));
        stop.go.notify_one();
        assert!(!made(late.await.unwrap()));
        assert_eq!(stand.object(KEY).as_deref(), Some("there"));
        assert_eq!(share(&base, LONG).inside(&at(1).claim(0)).await.unwrap(), Vec::<String>::new());
    }

    /// Passed by one that then went away itself, a holder starts over.
    #[tokio::test]
    async fn a_holder_that_was_passed_starts_over_when_no_one_has_the_key() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let stop = stand.stop(At::Arrival, placing);
        let passed = tokio::spawn({
            let share = share(&base, SHORT);
            async move { share.create(at(1), b"passed".to_vec(), None).await }
        });
        stop.reached().await;
        let gone = share(&base, SHORT);
        assert_eq!(gone.claim(at(1)).await.unwrap(), Some(1));
        gone.clear(&at(1).claim(0)).await.unwrap();
        stop.go.notify_one();
        assert!(made(passed.await.unwrap()));
        assert_eq!(stand.object(KEY).as_deref(), Some("passed"));
        assert!(stand.has(&at(1).claim(2)));
    }

    /// After an answer that never came the move may still be under way: the
    /// folder is not deleted from under it.
    #[tokio::test]
    async fn a_folder_that_may_still_be_moving_is_not_deleted() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let stop = stand.stop(At::Middle, placing);
        *stand.torn.lock().unwrap() = Some(placing);
        let torn = share(&base, LONG);
        let failed = torn.create(at(1), b"whole".to_vec(), None).await.map(|_| ()).unwrap_err();
        assert!(matches!(failed, TransportError::Unreachable { .. }), "{failed:?}");
        *stand.torn.lock().unwrap() = None;
        stop.reached().await;
        stop.go.notify_one();
        until(|| stand.has(KEY)).await;
        assert_eq!(stand.object(KEY).as_deref(), Some("whole"));
        assert!(!made(torn.create(at(1), b"whole".to_vec(), None).await), "it landed after all");
    }
}
