//! A share in this process, for the tests: one whose requests can be held,
//! torn and counted, and that is no better at moving than the servers it
//! stands for.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::extract::Request;
use axum::http::StatusCode as Status;
use axum::response::{IntoResponse, Response};
use efema_proto::{StreamId, StreamName};
use tokio::sync::Notify;
use tokio::time::Instant;

use super::Share;
use crate::http::Http;
use crate::store::Created;
use crate::store::layout::{Laid, Layout, Once};
use crate::transport::TransportError;

/// A batch's place in a stream, and the stream around it.
pub(super) static NOTES: LazyLock<StreamName> = LazyLock::new(|| "notes".parse().unwrap());
pub(super) const ID: &str = "00000000000000000000000000000000";
pub(super) const FLAT: Laid = Laid { id: StreamId::from_bytes([0; 16]), layout: Layout::Flat };
pub(super) const FOLDERS: Laid = Laid { layout: Layout::Folders, ..FLAT };
pub(super) const KEY: &str = "notes/00000000000000000000000000000000/b/99999999999999999998";

pub(super) fn at(first: u64) -> Once<'static> {
    Once::Batch(&NOTES, FLAT, first)
}

/// Whether a request - `MOVE from to`, `PUT at` - is one that is meant.
pub(super) type Asked = fn(&str) -> bool;

/// A share whose `MOVE` looks whether the name is free, and moves a
/// moment later over whatever came there in between - as Nextcloud and
/// ownCloud Infinite Scale do - and whose other methods do in one step
/// what they do.
#[derive(Default)]
pub(super) struct Stand {
    /// What is there: a file's body, or `None` for a folder.
    pub(super) things: Mutex<BTreeMap<String, Option<Vec<u8>>>>,
    pub(super) asked: Mutex<Vec<String>>,
    stops: Mutex<Vec<Arc<Stop>>>,
    /// Which requests are never answered, their connection torn.
    pub(super) torn: Mutex<Option<Asked>>,
    /// Which requests are answered with a fault, nothing done.
    pub(super) faulty: Mutex<Option<Asked>>,
    /// Which requests are refused with `423`, nothing done, and for how long
    /// after the first of them.
    pub(super) locked: Mutex<Option<(Asked, Duration)>>,
    pub(super) locked_since: Mutex<Option<Instant>>,
    /// Whether nothing is written, by anyone: as `rclone serve webdav
    /// --read-only` says it.
    pub(super) read_only: AtomicBool,
    /// Which requests for a folder a proxy in front sends twice, passing on
    /// what the second was told.
    pub(super) repeated: Mutex<Option<Asked>>,
    /// Whether a file is sent whole, whatever part of it is asked for.
    pub(super) whole: AtomicBool,
    /// How long a move takes between the look and the move.
    pub(super) gap: Duration,
}

/// Where a request is held.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum At {
    /// Before the server has looked at anything.
    Arrival,
    /// Between a move's look and the move.
    Middle,
}

/// Holds the first request that reads `what` until told to go on.
pub(super) struct Stop {
    at: At,
    what: Box<dyn Fn(&str) -> bool + Send + Sync>,
    reached: Notify,
    pub(super) go: Notify,
}

impl Stop {
    /// Waits for the request. A test that never sees it fails.
    pub(super) async fn reached(&self) {
        tokio::time::timeout(ENOUGH, self.reached.notified()).await.expect("the request that is waited for");
    }
}

/// Waits until `so`. A test where it never is fails.
pub(super) async fn until(so: impl Fn() -> bool) {
    let began = Instant::now();
    while !so() {
        assert!(began.elapsed() < ENOUGH, "it does not come to that");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

impl Stand {
    pub(super) async fn start(gap: Duration) -> (Arc<Self>, String) {
        let stand = Arc::new(Self { gap, ..Self::default() });
        let inside = ["b", "c", "o"].map(|name| format!("notes/{ID}/{name}"));
        for folder in
            ["", ".efema-temp", "notes", &format!("notes/{ID}")].into_iter().chain(inside.iter().map(|i| &**i))
        {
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

    pub(super) fn stop(&self, at: At, what: impl Fn(&str) -> bool + Send + Sync + 'static) -> Arc<Stop> {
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

    pub(super) fn has(&self, path: &str) -> bool {
        self.things.lock().unwrap().contains_key(path)
    }

    /// The object under `key`, as text.
    pub(super) fn object(&self, key: &str) -> Option<String> {
        let things = self.things.lock().unwrap();
        things.get(&format!("{key}/body")).map(|body| String::from_utf8(body.clone().unwrap()).unwrap())
    }

    pub(super) fn asked(&self, what: impl Fn(&str) -> bool) -> usize {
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

    async fn answer(&self, request: Request) -> Response {
        let method = request.method().to_string();
        let at = Self::path(request.uri().path());
        let to = Self::destination(&request);
        let deep = request.headers().get("depth").is_some_and(|depth| depth == "1");
        // `bytes=0-<last>` is all that is asked for.
        let last = request
            .headers()
            .get("range")
            .map(|range| range.to_str().unwrap().strip_prefix("bytes=0-").unwrap().parse::<usize>().unwrap());
        let what = Self::what(&request);
        self.asked.lock().unwrap().push(what.clone());
        if self.faulty.lock().unwrap().is_some_and(|faulty| faulty(&what)) {
            return Status::INTERNAL_SERVER_ERROR.into_response();
        }
        if let Some((held, long)) = *self.locked.lock().unwrap()
            && held(&what)
            && self.locked_since.lock().unwrap().get_or_insert_with(Instant::now).elapsed() < long
        {
            return Status::LOCKED.into_response();
        }
        self.stopped(At::Arrival, &what).await;
        let body = axum::body::to_bytes(request.into_body(), usize::MAX).await.unwrap().to_vec();

        let up = |path: &str| path.rsplit_once('/').map_or(String::new(), |(up, _)| up.to_string());
        let say = |status: Status| status.into_response();
        if self.read_only.load(Ordering::Relaxed) {
            match method.as_str() {
                "MKCOL" | "DELETE" => return say(Status::METHOD_NOT_ALLOWED),
                "PUT" => return say(Status::NOT_FOUND),
                "MOVE" => return say(Status::FORBIDDEN),
                _ => {}
            }
        }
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
            "PUT" if !things.contains_key(&up(&at)) => say(Status::NOT_FOUND),
            "MKCOL" | "PUT" => {
                things.insert(at, (method == "PUT").then_some(body));
                let again = method == "MKCOL" && self.repeated.lock().unwrap().is_some_and(|again| again(&what));
                say(if again { Status::METHOD_NOT_ALLOWED } else { Status::CREATED })
            }
            _ if !there => say(Status::NOT_FOUND),
            "GET" => {
                let file = things[&at].clone().unwrap();
                match last {
                    Some(last) if !self.whole.load(Ordering::Relaxed) => {
                        let part = file[..file.len().min(last + 1)].to_vec();
                        let range = format!("bytes 0-{}/{}", part.len() - 1, file.len());
                        (Status::PARTIAL_CONTENT, [("content-range", range)], part).into_response()
                    }
                    _ => file.into_response(),
                }
            }
            "DELETE" => {
                things.retain(|path, _| path != &at && !path.starts_with(&format!("{at}/")));
                say(Status::NO_CONTENT)
            }
            "PROPFIND" => {
                let inside = things.keys().filter(|path| deep && up(path) == at && !path.is_empty());
                let hrefs = std::iter::once(&at).chain(inside);
                let listed = hrefs.map(|path| format!("<response><href>/dav/{path}/</href></response>"));
                (Status::MULTI_STATUS, listed.collect::<String>()).into_response()
            }
            other => panic!("{other} is not asked of a share"),
        }
    }
}

/// The share at `base`, as one device reaches it.
pub(super) fn share(base: &str, patience: Duration) -> Share {
    Share {
        base: base.to_string(),
        user: "me".into(),
        password: "pw".into(),
        http: Http::new(&base.parse().unwrap(), |client| client).unwrap(),
        patience,
        last: Mutex::new(None),
    }
}

pub(super) fn made(created: Result<Created, TransportError>) -> bool {
    matches!(created.unwrap(), Created::Made)
}

/// A move onto the key, from anywhere.
pub(super) fn placing(asked: &str) -> bool {
    asked.starts_with("MOVE ") && asked.ends_with(&format!(" {KEY}"))
}

pub(super) const LONG: Duration = Duration::from_secs(600);
pub(super) const ENOUGH: Duration = Duration::from_secs(10);
pub(super) const SHORT: Duration = Duration::from_millis(100);
