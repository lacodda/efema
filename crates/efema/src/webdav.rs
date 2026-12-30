//! The transport to a WebDAV share: sync through a folder on a disk someone
//! else runs - a Nextcloud, a NAS, a hosted drive - with no server of one's
//! own.
//!
//! A share keeps a stream in the layout a bucket does, key for key, with one
//! difference. What keeps a stream in order is a write that creates
//! something only if nothing is there, and that two writers can never both
//! win. S3 promises that of `PUT` with `If-None-Match: *`. WebDAV promises
//! it of nothing, and Apache, the server under many a NAS and hosted drive,
//! takes that header and breaks it: it checks the condition when a request
//! arrives and writes when its body has, so two uploads that start together
//! both succeed. So on a share each object created once is a collection under
//! its key, holding the object as `body`, filled under `.efema-temp/` where
//! nothing reads and moved into place whole (`MOVE` with `Overwrite: F`).
//!
//! On a file system that move is a rename, which never puts a folder where
//! one with something in it stands. On a server that keeps its files another
//! way - Nextcloud, ownCloud Infinite Scale - it lets two through that meet.
//! So writers of one key come one at a time: `claim` has how.

mod claim;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use efema_proto::wire::{Batch, Heads, Limits, Page, ProblemCode, Watch, Written};
use efema_proto::{Cursor, StreamName};
use reqwest::{Method, StatusCode, Url};

use crate::http::Http;
use crate::relay::{InvalidUrl, address};
use crate::store::layout::{self, Summary};
use crate::store::{self, Answer, Created, Glance, Object, Store, Streams, problem, xml};
use crate::transport::{Transport, TransportError};
use claim::Placed;

/// What a listing asks of each thing in a collection: only what it is.
const PROPFIND: &str =
    r#"<?xml version="1.0" encoding="utf-8"?><propfind xmlns="DAV:"><prop><resourcetype/></prop></propfind>"#;

/// How many collections making one may take, the share's own folder
/// included: deeper than any key efema writes.
const DEPTH: usize = 16;

/// How long a connection is kept for the next request: less than the five
/// seconds after which Apache hangs up on a quiet one. A wait looks at a
/// share that often as well ([`WebDav::POLL`]), and a look sent just as the
/// server hangs up is never answered.
const KEPT: Duration = Duration::from_secs(4);

/// How many times a request refused with `423` is sent again.
const LOCKED_TRIES: u32 = 10;

/// The pause before the `attempt`-th sending of a request refused with
/// `423`: growing from 20 ms to half a second, with up to as much again at
/// random, so that writers locked out together do not come back together.
fn pause(attempt: u32) -> Duration {
    let base = 20u64 << attempt.min(5).saturating_sub(1);
    let base = base.min(500);
    let mut byte = [0u8; 1];
    let spread = match getrandom::fill(&mut byte) {
        Ok(()) => base * u64::from(byte[0]) / 255,
        Err(_) => base / 2,
    };
    Duration::from_millis(base + spread)
}

/// A WebDAV share - a folder on a Nextcloud, a NAS, a hosted drive, an
/// Apache with `mod_dav` - reached with a login its owner handed out.
/// Streams live in it as files and folders, sealed like on a relay: whoever
/// runs the server sees names, sizes and times, and none of what was
/// written.
///
/// The server must refuse to move a folder onto a name that is taken
/// (`MOVE` with `Overwrite: F`), in one step. Apache's `mod_dav` does, and
/// the tests run against it. Before its first write a `WebDav` checks the
/// refusal by moving a folder onto one of its own twice, and refuses to
/// write to a share that lets the second through - a stream there would fork
/// without a word.
///
/// Nothing on a share wakes a device that waits: a wait looks again every
/// [`WebDav::POLL`].
///
/// `url` is the folder's address, `https://`, or `http://` to this machine;
/// the folder is made if it is not there and the one above it is. The login
/// goes with every request (HTTP Basic), which is why plain HTTP goes
/// nowhere else.
///
/// ```
/// use efema::WebDav;
///
/// let share = WebDav::new("https://cloud.example.com/remote.php/dav/files/me/sync/", "me", "an app password")?;
/// assert_eq!(share.to_string(), "https://cloud.example.com/remote.php/dav/files/me/sync");
/// assert!(WebDav::new("http://192.0.2.1/sync", "me", "an app password").is_err());
/// assert!(WebDav::new("http://127.0.0.1:8080/sync", "me", "an app password").is_ok());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct WebDav(Arc<Streams<Share>>);

/// A share as a [`Store`].
pub(crate) struct Share {
    /// The folder's address, without a `/` at the end.
    base: String,
    user: String,
    password: String,
    http: Http,
    /// How long the first claim on a key is left to its holder.
    patience: Duration,
}

/// A name no one else uses.
fn random_name() -> Result<String, TransportError> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| TransportError::Unreachable {
        at: "the system's random number generator".into(),
        source: Box::new(e),
    })?;
    Ok(random.iter().map(|b| format!("{b:02x}")).collect())
}

/// How making a collection went.
enum Making {
    /// It is there: made now, or before.
    There,
    /// The collection it goes in is not there.
    NoParent,
}

impl WebDav {
    /// How often a wait looks at the share again.
    pub const POLL: Duration = store::POLL;

    /// The share at `url`, reached as `user` with `password`: `https://`, or
    /// `http://` to this machine.
    ///
    /// # Errors
    ///
    /// [`InvalidUrl`] when `url` is not an HTTP address, is plain HTTP to
    /// another machine, or `user` is empty or holds a `:`, which HTTP Basic
    /// cannot carry.
    pub fn new(url: &str, user: &str, password: &str) -> Result<Self, InvalidUrl> {
        const WHAT: &str = "a WebDAV share";
        let parsed = address(url, WHAT)?;
        if user.is_empty() || user.contains(':') || user.chars().any(char::is_control) {
            return Err(InvalidUrl::new(url, WHAT, "the user is a name without ':' in it"));
        }
        // The login goes with every request: an answer that sends one
        // elsewhere is not followed there.
        let http = Http::new(|client| client.redirect(reqwest::redirect::Policy::none()).pool_idle_timeout(KEPT))
            .map_err(|e| InvalidUrl::new(url, WHAT, &e.to_string()))?;
        Ok(Self(Arc::new(Streams::new(Share {
            base: parsed.as_str().trim_end_matches('/').to_string(),
            user: user.to_string(),
            password: password.to_string(),
            http,
            patience: claim::PATIENCE,
        }))))
    }
}

/// The collection `key` is in: `""` for the share's own folder, `None` for
/// the folder itself.
fn parent(key: &str) -> Option<&str> {
    match key.rsplit_once('/') {
        Some((up, _)) => Some(up),
        None if key.is_empty() => None,
        None => Some(""),
    }
}

/// `text` with every `%XX` it holds turned back into its byte.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[at] == b'%'
            && let (Some(high), Some(low)) =
                (bytes.get(at + 1).copied().and_then(hex), bytes.get(at + 2).copied().and_then(hex))
        {
            out.push((high * 16 + low) as u8);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The names of what a listing of the collection at `listed` holds - each
/// address in it but the collection's own, which must be right inside it.
fn children(listed: &Url, xml: &str) -> Result<Vec<String>, String> {
    let hrefs = xml::local(xml, "href").ok_or("a listing that does not read")?;
    let own = decode(listed.path());
    let own = own.trim_end_matches('/');
    let mut names = Vec::new();
    for href in hrefs {
        let path = listed.join(href.trim()).map_err(|_| format!("a listing with {href} in it"))?;
        let path = decode(path.path());
        let path = path.trim_end_matches('/');
        if path == own {
            continue;
        }
        match path.strip_prefix(own).and_then(|rest| rest.strip_prefix('/')) {
            Some(name) if !name.is_empty() && !name.contains('/') => names.push(name.to_string()),
            _ => return Err(format!("a listing of {own} with {path} in it")),
        }
    }
    Ok(names)
}

impl Share {
    /// The address of `key`: the share's folder for `""`.
    fn url(&self, key: &str) -> String {
        format!("{}/{key}", self.base)
    }

    /// The address of the collection `key`, with its `/`.
    fn collection(&self, key: &str) -> String {
        if key.is_empty() { format!("{}/", self.base) } else { format!("{}/{key}/", self.base) }
    }

    /// Sends a request with the login on it, and reads the answer whole.
    ///
    /// A `423` is sent again, after a pause that grows, for a few seconds: a
    /// server that holds a name for as long as a request on it lasts - as
    /// Go's `x/net/webdav` under `rclone serve webdav` does - refuses a
    /// second request on the name with it, before doing anything. A name
    /// still locked after that is answered as it is.
    async fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> Result<Answer, TransportError> {
        let method = Method::from_bytes(method.as_bytes()).expect("a method efema sends is a token");
        let body = body.map(Bytes::from);
        let mut attempt = 0;
        loop {
            let mut request = self.http.request(method.clone(), url).basic_auth(&self.user, Some(&self.password));
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let answer = store::exchange(&self.http, request, body.clone(), &self.base()).await?;
            if answer.status != StatusCode::LOCKED || attempt == LOCKED_TRIES {
                return Ok(answer);
            }
            attempt += 1;
            tokio::time::sleep(pause(attempt)).await;
        }
    }

    fn not_protocol(&self, reason: String) -> TransportError {
        TransportError::NotProtocol { at: self.base(), reason }
    }

    fn refusal(&self, code: ProblemCode, message: String) -> TransportError {
        let mut problem = problem(code, message);
        if problem.code == ProblemCode::RateLimited {
            problem.retry = Some(1);
        }
        TransportError::Refused { at: self.base(), problem: Box::new(problem) }
    }

    /// What an answer that is not a success says, in the protocol's terms.
    fn refused(&self, answer: &Answer) -> TransportError {
        let status = answer.status;
        let code = match status {
            StatusCode::UNAUTHORIZED => ProblemCode::Unauthorized,
            StatusCode::FORBIDDEN => ProblemCode::Forbidden,
            // Someone holds a lock on it, or the server wants a pause.
            StatusCode::LOCKED | StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => {
                ProblemCode::RateLimited
            }
            StatusCode::INSUFFICIENT_STORAGE => ProblemCode::QuotaExceeded,
            _ if status.is_server_error() => ProblemCode::Internal,
            _ => return self.not_protocol(format!("a {status} answer that is not WebDAV's")),
        };
        self.refusal(code, format!("{status} from the share"))
    }

    /// What an answer refusing a write says: a login that only reads is
    /// told from one the share does not take, and from no share at all, by
    /// asking to read.
    async fn write_refused(&self, answer: &Answer) -> TransportError {
        if !matches!(answer.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED) {
            return self.refused(answer);
        }
        let read = match self.send("PROPFIND", &self.collection(""), &[("depth", "0")], None).await {
            Ok(read) => read,
            Err(e) => return e,
        };
        match read.status {
            StatusCode::MULTI_STATUS => self.refusal(
                ProblemCode::Forbidden,
                format!("{} from the share: the login reads it, and does not write to it", answer.status),
            ),
            StatusCode::NOT_FOUND => self.refusal(
                ProblemCode::NotFound,
                "the share's folder is not there, and the login does not make it".to_string(),
            ),
            _ => self.refused(&read),
        }
    }

    /// Whether the collection `key` is there. Only a share that says so
    /// has nothing there: a fault, or a refusal, is not a "no" the order of
    /// a stream could stand on.
    async fn holds(&self, key: &str) -> Result<bool, TransportError> {
        let answer = self.send("PROPFIND", &self.collection(key), &[("depth", "0")], None).await?;
        match answer.status {
            StatusCode::MULTI_STATUS => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            _ => Err(self.refused(&answer)),
        }
    }

    /// Makes the collection `key`, if it is not there.
    async fn mkcol(&self, key: &str) -> Result<Making, TransportError> {
        let answer = self.send("MKCOL", &self.collection(key), &[], None).await?;
        match answer.status {
            // Made - or something is there: under the share's folder, a
            // collection efema made.
            StatusCode::CREATED | StatusCode::METHOD_NOT_ALLOWED => Ok(Making::There),
            StatusCode::CONFLICT => Ok(Making::NoParent),
            // Made by someone else between the server's look and its own
            // making - which the file system refused, and Apache answers
            // with `403`.
            _ if self.holds(key).await? => Ok(Making::There),
            _ => Err(self.write_refused(&answer).await),
        }
    }

    /// Makes the collection `key` and every one above it that is not there:
    /// from it upwards to the first that can be made, then down again.
    async fn make(&self, key: &str) -> Result<(), TransportError> {
        let mut pending = vec![key];
        for _ in 0..DEPTH * 2 {
            let Some(&top) = pending.last() else {
                return Ok(());
            };
            match self.mkcol(top).await? {
                Making::There => {
                    pending.pop();
                }
                Making::NoParent => match parent(top) {
                    Some(up) if pending.len() < DEPTH => pending.push(up),
                    _ => {
                        return Err(self.refusal(
                            ProblemCode::NotFound,
                            "the folder the share's folder goes in is not there".to_string(),
                        ));
                    }
                },
            }
        }
        if pending.is_empty() {
            Ok(())
        } else {
            Err(self.not_protocol(format!("{key} is made, and the share says it has nothing to go in")))
        }
    }

    /// Writes `body` under `key` once the collection it goes in is there.
    async fn write(&self, key: &str, body: Vec<u8>) -> Result<(), TransportError> {
        let mut answer = self.send("PUT", &self.url(key), &[], Some(body.clone())).await?;
        if let Some(up) = parent(key) {
            let nothing_to_go_in = match answer.status {
                // By the book, and Nextcloud.
                StatusCode::CONFLICT | StatusCode::NOT_FOUND => true,
                // ownCloud Infinite Scale, of an empty file: a fault, whose
                // reason a look tells.
                status if status.is_server_error() => !self.holds(up).await?,
                _ => false,
            };
            if nothing_to_go_in {
                self.make(up).await?;
                answer = self.send("PUT", &self.url(key), &[], Some(body)).await?;
            }
        }
        if answer.status.is_success() { Ok(()) } else { Err(self.write_refused(&answer).await) }
    }

    /// Asks for the collection `from` to be moved to `to` if nothing is there.
    async fn shift(&self, from: &str, to: &str) -> Result<Answer, TransportError> {
        let destination = self.collection(to);
        let headers = [("destination", destination.as_str()), ("overwrite", "F")];
        self.send("MOVE", &self.collection(from), &headers, None).await
    }

    /// Fills a collection of its own under `.efema-temp/` with `body`: its
    /// name, and its key.
    async fn fill(&self, body: Vec<u8>) -> Result<(String, String), TransportError> {
        let name = random_name()?;
        let filled = format!("{}/{name}", layout::TEMP);
        self.make(&filled).await?;
        match self.write(&format!("{filled}/{}", layout::BODY), body).await {
            Ok(()) => Ok((name, filled)),
            Err(e) => {
                self.discard(&filled).await;
                Err(e)
            }
        }
    }

    /// Deletes a collection of this writer's own, that no one reads and no
    /// request still under way moves: nothing is lost if this fails.
    /// Nextcloud is asked not to keep it in the trash.
    async fn discard(&self, key: &str) {
        let _ = self.send("DELETE", &self.collection(key), &[("x-nc-skip-trashbin", "true")], None).await;
    }

    /// Moves the collection `from` to `to` if no one holds `to`.
    async fn place(&self, from: &str, to: &str) -> Result<Placed, TransportError> {
        let mut tried = false;
        loop {
            let answer = self.shift(from, to).await?;
            match answer.status {
                status if status.is_success() => return Ok(Placed::Made),
                StatusCode::PRECONDITION_FAILED => return Ok(Placed::Taken),
                StatusCode::UNAUTHORIZED | StatusCode::METHOD_NOT_ALLOWED => {
                    return Err(self.write_refused(&answer).await);
                }
                // The collection `to` goes in is not there - `409`, or
                // Apache's `500` - or someone took `to` between the
                // server's look and its rename, which the file system
                // refused: once its collection is made, the next try tells.
                _ if !tried => {
                    tried = true;
                    if let Some(up) = parent(to) {
                        self.make(up).await?;
                    }
                }
                _ if self.holds(to).await? => return Ok(Placed::Taken),
                // Moved out of this writer's reach.
                _ if !self.holds(from).await? => return Ok(Placed::Passed),
                _ => return Err(self.write_refused(&answer).await),
            }
        }
    }
}

impl Store for Share {
    const NAME: &'static str = "share";
    const CONDITION: &'static str = "Overwrite: F";

    fn base(&self) -> String {
        self.base.clone()
    }

    /// The object's `body`, in its collection.
    async fn get(&self, key: &str) -> Result<Option<Object>, TransportError> {
        let answer = self.send("GET", &self.url(&format!("{key}/{}", layout::BODY)), &[], None).await?;
        match answer.status {
            status if status.is_success() => Ok(Some(Object { body: answer.body, kept: None })),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(self.refused(&answer)),
        }
    }

    /// The batch, whole: a share keeps nothing beside a file.
    async fn glance(&self, key: &str, _first: u64) -> Result<Glance, TransportError> {
        Ok(self.get(key).await?.map_or(Glance::Missing, Glance::Whole))
    }

    async fn put(&self, key: &str, body: Vec<u8>) -> Result<(), TransportError> {
        self.write(key, body).await
    }

    /// Fills a collection of its own, and moves it to `key` while no other
    /// writer does: see [`claim`].
    async fn create(&self, key: &str, body: Vec<u8>, _summary: Option<Summary>) -> Result<Created, TransportError> {
        self.create_claimed(key, body).await
    }

    /// The move alone: whether the share refuses it onto a name that is
    /// taken.
    async fn create_bare(&self, key: &str, body: Vec<u8>) -> Result<Created, TransportError> {
        let (_, filled) = self.fill(body).await?;
        match self.place(&filled, key).await? {
            Placed::Made => Ok(Created::Made),
            Placed::Taken => {
                self.discard(&filled).await;
                Ok(Created::Taken)
            }
            Placed::Passed => Err(self.not_protocol(format!("{filled} was filled, and is not there"))),
        }
    }

    /// A `PROPFIND` of the collection, sorted and cut here: a share lists a
    /// collection whole, in no order.
    async fn list(&self, prefix: &str, after: Option<&str>, max: Option<usize>) -> Result<Vec<String>, TransportError> {
        let collection = prefix.trim_end_matches('/');
        let url = self.collection(collection);
        let headers = [("depth", "1"), ("content-type", "application/xml; charset=utf-8")];
        let answer = self.send("PROPFIND", &url, &headers, Some(PROPFIND.as_bytes().to_vec())).await?;
        match answer.status {
            StatusCode::MULTI_STATUS => {}
            StatusCode::NOT_FOUND => return Ok(Vec::new()),
            _ => return Err(self.refused(&answer)),
        }
        let text = std::str::from_utf8(&answer.body)
            .map_err(|_| self.not_protocol("a listing that is not text".to_string()))?;
        let listed = Url::parse(&url).expect("the share's own address parses");
        let mut keys: Vec<String> = children(&listed, text)
            .map_err(|reason| self.not_protocol(reason))?
            .into_iter()
            .map(|name| format!("{collection}/{name}"))
            .filter(|key| after.is_none_or(|after| key.as_str() > after))
            .collect();
        keys.sort();
        keys.truncate(max.unwrap_or(usize::MAX));
        Ok(keys)
    }
}

impl fmt::Display for WebDav {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.store.base)
    }
}

impl fmt::Debug for WebDav {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WebDav({}, as {})", self.0.store.base, self.0.store.user)
    }
}

impl Transport for WebDav {
    fn describe(&self) -> String {
        self.0.store.base()
    }

    /// The protocol's defaults, with no quota and nothing counted - and
    /// whether the login writes, learnt by creating the probe.
    async fn limits(&self) -> Result<Limits, TransportError> {
        self.0.limits().await
    }

    async fn append(&self, stream: &StreamName, batch: &Batch) -> Result<Written, TransportError> {
        self.0.append(stream, batch).await
    }

    async fn read(&self, stream: &StreamName, after: Option<&Cursor>, limit: usize) -> Result<Page, TransportError> {
        self.0.read(stream, after, limit).await
    }

    async fn wait(&self, watches: &[Watch], timeout: Duration) -> Result<Heads, TransportError> {
        self.0.wait(watches, timeout).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_name_is_tried_again_for_a_few_seconds_at_most() {
        let pauses: Vec<Duration> = (1..=LOCKED_TRIES).map(pause).collect();
        assert!(pauses.iter().all(|p| *p >= Duration::from_millis(20) && *p <= Duration::from_secs(1)), "{pauses:?}");
        assert!(pause(1) <= Duration::from_millis(40) && pause(LOCKED_TRIES) >= Duration::from_millis(320));
        let most: Duration = (1..=LOCKED_TRIES).map(|_| Duration::from_secs(1)).sum();
        assert!(most <= Duration::from_secs(10));
    }

    #[test]
    fn a_share_is_its_folder_and_the_login_a_name_without_a_colon() {
        let share = WebDav::new("https://dav.example.com/files/me/sync/", "me", "pw").unwrap();
        assert_eq!(share.describe(), "https://dav.example.com/files/me/sync");
        assert_eq!(share.0.store.collection(""), "https://dav.example.com/files/me/sync/");
        assert_eq!(share.0.store.collection("notes/stream"), "https://dav.example.com/files/me/sync/notes/stream/");
        assert_eq!(share.0.store.url("notes/stream/body"), "https://dav.example.com/files/me/sync/notes/stream/body");
        let root = WebDav::new("http://[::1]:8080", "me", "pw").unwrap();
        assert_eq!(root.0.store.collection(""), "http://[::1]:8080/");
        for (url, user) in [
            ("http://dav.example.com/sync", "me"),
            ("https://dav.example.com/sync?x=1", "me"),
            ("https://dav.example.com/sync", ""),
            ("https://dav.example.com/sync", "me:you"),
            ("ftp://127.0.0.1/sync", "me"),
        ] {
            assert!(WebDav::new(url, user, "pw").is_err(), "{url} as {user:?} is taken");
        }
    }

    #[tokio::test]
    async fn a_connection_is_let_go_before_the_server_hangs_up() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        assert!(KEPT < WebDav::POLL);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let share = WebDav::new(&format!("http://{}/dav", listener.local_addr().unwrap()), "me", "pw").unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = connections.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                counted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    // Every request comes in one piece, and nothing is there.
                    let mut request = [0; 4096];
                    while stream.read(&mut request).await.is_ok_and(|read| read > 0) {
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await.unwrap();
                    }
                });
            }
        });
        let look = async || assert!(share.0.store.get("notes/stream").await.unwrap().is_none());
        look().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        look().await;
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        tokio::time::sleep(KEPT + Duration::from_millis(100)).await;
        look().await;
        assert_eq!(connections.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_password_is_not_in_what_a_share_prints() {
        let share = WebDav::new("https://dav.example.com/sync", "me", "correct horse").unwrap();
        let printed = format!("{share:?} {share}");
        assert_eq!(printed, "WebDav(https://dav.example.com/sync, as me) https://dav.example.com/sync");
    }

    #[test]
    fn a_key_goes_in_the_collection_above_it() {
        assert_eq!(parent("notes/0123/b/9998"), Some("notes/0123/b"));
        assert_eq!(parent("notes"), Some(""));
        assert_eq!(parent(""), None);
    }

    #[test]
    fn an_address_is_decoded_byte_by_byte() {
        assert_eq!(decode("/sp%20ace/caf%C3%A9/a%2Fb"), "/sp ace/café/a/b");
        assert_eq!(decode("/100%/%zz/%4"), "/100%/%zz/%4");
    }

    #[test]
    fn a_listing_names_what_is_right_inside_the_collection() {
        let listed = Url::parse("http://127.0.0.1:28080/sp%20ace/b/").unwrap();
        let xml = |hrefs: &[&str]| {
            hrefs.iter().map(|href| format!("<D:response><D:href>{href}</D:href></D:response>")).collect::<String>()
        };
        let names = children(
            &listed,
            &xml(&[
                "/sp%20ace/b/",
                "/sp%20ace/b/00000000000000000005",
                "http://127.0.0.1:28080/sp%20ace/b/99999999999999999998/",
                "/sp ace/b/x",
            ]),
        )
        .unwrap();
        assert_eq!(names, ["00000000000000000005", "99999999999999999998", "x"]);
        // A server that answers for another collection, or deeper.
        assert!(children(&listed, &xml(&["/other/b/1"])).is_err());
        assert!(children(&listed, &xml(&["/sp%20ace/b/1/2"])).is_err());
        assert!(children(&listed, &xml(&["/sp%20ace/bx"])).is_err());
        assert_eq!(children(&listed, "").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn a_refusal_of_the_share_is_said_in_the_protocol() {
        let share = WebDav::new("https://dav.example.com/sync", "me", "pw").unwrap();
        let code = |status: u16| {
            let answer = Answer {
                status: StatusCode::from_u16(status).unwrap(),
                headers: reqwest::header::HeaderMap::new(),
                body: b"<html>an error page</html>".to_vec(),
            };
            share.0.store.refused(&answer)
        };
        let codes: Vec<Option<ProblemCode>> =
            [401, 403, 423, 429, 503, 507, 500].map(|s| code(s).code().cloned()).into();
        assert_eq!(
            codes,
            [
                Some(ProblemCode::Unauthorized),
                Some(ProblemCode::Forbidden),
                Some(ProblemCode::RateLimited),
                Some(ProblemCode::RateLimited),
                Some(ProblemCode::RateLimited),
                Some(ProblemCode::QuotaExceeded),
                Some(ProblemCode::Internal),
            ]
        );
        let TransportError::Refused { problem, .. } = code(423) else { panic!("a refusal") };
        assert_eq!(problem.retry, Some(1));
        assert!(matches!(code(418), TransportError::NotProtocol { .. }));
    }
}
