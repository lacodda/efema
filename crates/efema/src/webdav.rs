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
#[cfg(test)]
mod stand;

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use efema_proto::wire::{Batch, Heads, Limits, Page, ProblemCode, Watch, Written};
use efema_proto::{Cursor, StreamName};
use reqwest::{Method, StatusCode, Url};

use crate::http::Http;
use crate::relay::{InvalidUrl, address};
use crate::store::layout::{self, Layout, Once, Summary};
use crate::store::{self, Answer, Created, Glance, Object, Store, Streams, problem, xml};
use crate::transport::{Transport, TransportError};
use claim::Placed;

/// What a listing asks of each thing in a collection: only what it is.
const PROPFIND: &str =
    r#"<?xml version="1.0" encoding="utf-8"?><propfind xmlns="DAV:"><prop><resourcetype/></prop></propfind>"#;

/// What is asked of a batch to learn its summary: enough for all of most.
const START: &str = "bytes=0-16383";

/// How many collections making one may take, the share's own folder
/// included: deeper than any key efema writes.
const DEPTH: usize = 16;

/// How long a connection is kept for the next request: less than the five
/// seconds after which Apache hangs up on a quiet one. A wait looks at a
/// share that often as well ([`WebDav::POLL`]), and a look sent just as the
/// server hangs up is never answered.
const KEPT: Duration = Duration::from_secs(4);

/// How long a request refused with `423` is sent again for. A name is held
/// for as long as a request on it lasts, and with several devices writing at
/// once a small server takes seconds for one.
const LOCKED_FOR: Duration = Duration::from_secs(20);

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
/// (`MOVE` with `Overwrite: F`), and let one of two have a folder both make
/// or move away. The tests run against Apache, rclone, Nextcloud and
/// ownCloud Infinite Scale. Before its first write a `WebDav` checks the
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
    /// How long the first claim on an object is left to its holder.
    patience: Duration,
    /// The collection the last object went in.
    last: Mutex<Option<String>>,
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
    /// It was not there, and is now.
    Made,
    /// Something was there already, or so the server says: it has the same
    /// answer for a name that is taken and for a write it takes from nobody.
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
        let http =
            Http::new(&parsed, |client| client.redirect(reqwest::redirect::Policy::none()).pool_idle_timeout(KEPT))
                .map_err(|e| InvalidUrl::new(url, WHAT, &e.to_string()))?;
        Ok(Self(Arc::new(Streams::new(Share {
            base: parsed.as_str().trim_end_matches('/').to_string(),
            user: user.to_string(),
            password: password.to_string(),
            http,
            patience: claim::PATIENCE,
            last: Mutex::new(None),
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
    /// A `423` is sent again, after a pause that grows, for [`LOCKED_FOR`]: a
    /// server that holds a name for as long as a request on it lasts - as
    /// Go's `x/net/webdav` under `rclone serve webdav` does, and Nextcloud -
    /// refuses a second request on the name with it, before doing anything. A
    /// name still locked after that is answered as it is.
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
        let began = Instant::now();
        loop {
            let mut request = self.http.request(method.clone(), url).basic_auth(&self.user, Some(&self.password));
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let answer = store::exchange(&self.http, request, body.clone(), &self.base()).await?;
            if answer.status != StatusCode::LOCKED || began.elapsed() >= LOCKED_FOR {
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
        match answer.status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED => {
                self.writes_refused(answer.status).await
            }
            _ => self.refused(answer),
        }
    }

    /// What it means that the share answered a write with `status`, as it
    /// answers one it does not allow.
    async fn writes_refused(&self, status: StatusCode) -> TransportError {
        let read = match self.send("PROPFIND", &self.collection(""), &[("depth", "0")], None).await {
            Ok(read) => read,
            Err(e) => return e,
        };
        match read.status {
            StatusCode::MULTI_STATUS => self.refusal(
                ProblemCode::Forbidden,
                format!("{status} from the share: the login reads it, and does not write to it"),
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

    /// Makes the collection an object goes in, if the one before went in
    /// another: a batch that starts a new folder finds it there instead of
    /// being refused first. `place` makes one that is missed here.
    async fn ready(&self, up: &str) -> Result<(), TransportError> {
        let last = || self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if last().as_deref().is_some_and(|last| last != up) {
            self.make(up).await?;
        }
        *last() = Some(up.to_string());
        Ok(())
    }

    /// Makes the collection `key`, if it is not there.
    async fn mkcol(&self, key: &str) -> Result<Making, TransportError> {
        let answer = self.send("MKCOL", &self.collection(key), &[], None).await?;
        match answer.status {
            StatusCode::CREATED => Ok(Making::Made),
            // Under the share's folder, a collection efema made.
            StatusCode::METHOD_NOT_ALLOWED => Ok(Making::There),
            StatusCode::CONFLICT => Ok(Making::NoParent),
            // Made by someone else between the server's look and its own
            // making - which the file system refused, and Apache answers
            // with `403`.
            _ if self.holds(key).await? => Ok(Making::There),
            _ => Err(self.write_refused(&answer).await),
        }
    }

    /// Makes the collection `key` and every one above it that is not there:
    /// from it upwards to the first that can be made, then down again. Says
    /// whether `key` was made, or was there.
    async fn make(&self, key: &str) -> Result<bool, TransportError> {
        let mut pending = vec![key];
        for _ in 0..DEPTH * 2 {
            let Some(&top) = pending.last() else { break };
            match self.mkcol(top).await? {
                making @ (Making::Made | Making::There) => {
                    pending.pop();
                    if pending.is_empty() {
                        return Ok(matches!(making, Making::Made));
                    }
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
        Err(self.not_protocol(format!("{key} is made, and the share says it has nothing to go in")))
    }

    /// Writes `body` under `key`, in a collection that is there: of one that
    /// is not each server says so its own way, `409`, `404` or `500`.
    async fn write(&self, key: &str, body: Vec<u8>) -> Result<(), TransportError> {
        let answer = self.send("PUT", &self.url(key), &[], Some(body)).await?;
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
        // No one else has the name: a share that says it is taken, and has
        // nothing there, takes no writes (`rclone serve webdav --read-only`).
        if !self.make(&filled).await? && !self.holds(&filled).await? {
            return Err(self.writes_refused(StatusCode::METHOD_NOT_ALLOWED).await);
        }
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
    const LAYOUT: Layout = Layout::Folders;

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

    /// The start of the batch, which has its summary - and is most batches
    /// whole. Of one laid out without a summary, all of it.
    async fn glance(&self, key: &str, layout: Layout, _first: u64) -> Result<Glance, TransportError> {
        if layout == Layout::Flat {
            return Ok(self.get(key).await?.map_or(Glance::Missing, Glance::Whole));
        }
        let url = self.url(&format!("{key}/{}", layout::BODY));
        let answer = self.send("GET", &url, &[("range", START)], None).await?;
        match answer.status {
            StatusCode::NOT_FOUND => Ok(Glance::Missing),
            // `bytes 0-16383/70000`: a part, unless it is as long as all of it.
            StatusCode::PARTIAL_CONTENT => {
                let all = answer.header("content-range").and_then(|range| range.rsplit('/').next()?.parse().ok());
                if all == Some(answer.body.len() as u64) {
                    return Ok(Glance::Whole(Object { body: answer.body, kept: None }));
                }
                Summary::of_start(&answer.body)
                    .map(Glance::Summary)
                    .ok_or_else(|| self.not_protocol(format!("{key} is not a batch: it does not start with a summary")))
            }
            // A server that knows no ranges sends all of it.
            status if status.is_success() => Ok(Glance::Whole(Object { body: answer.body, kept: None })),
            _ => Err(self.refused(&answer)),
        }
    }

    /// An empty file, in a collection of the batch's own.
    async fn offer(&self, key: &str) -> Result<(), TransportError> {
        if let Some(up) = parent(key) {
            self.make(up).await?;
        }
        self.write(key, Vec::new()).await
    }

    /// Fills a collection of its own, and moves it to the object's key while
    /// no other writer does: see [`claim`].
    async fn create(
        &self,
        object: Once<'_>,
        body: Vec<u8>,
        _summary: Option<Summary>,
    ) -> Result<Created, TransportError> {
        self.create_claimed(object, body).await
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

    /// Folder by folder, the first name first, until there are enough: a
    /// folder is looked into only when the ones before it held too little.
    async fn list(
        &self,
        prefix: &str,
        depth: usize,
        after: Option<&str>,
        max: Option<usize>,
    ) -> Result<Vec<String>, TransportError> {
        let max = max.unwrap_or(usize::MAX);
        let mut found = Vec::new();
        let mut folders = vec![(prefix.trim_end_matches('/').to_string(), depth)];
        while found.len() < max
            && let Some((folder, depth)) = folders.pop()
        {
            let mut keys = self.inside(&folder).await?;
            if depth <= 1 {
                keys.retain(|key| after.is_none_or(|after| key.as_str() > after));
                found.extend(keys);
            } else {
                // The folder `after` is in may hold keys that come after it.
                keys.retain(|key| after.is_none_or(|after| after.get(..key.len()).is_none_or(|up| key.as_str() >= up)));
                folders.extend(keys.into_iter().rev().map(|key| (key, depth - 1)));
            }
        }
        found.truncate(max);
        Ok(found)
    }
}

impl Share {
    /// The keys right inside a collection, sorted: a `PROPFIND`, which lists
    /// it whole and in no order. A name efema does not write is passed over -
    /// a system that shows the share to people leaves files of its own in
    /// every folder they open (`.DS_Store`, `@eaDir`, `Thumbs.db`).
    async fn inside(&self, collection: &str) -> Result<Vec<String>, TransportError> {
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
            .filter(|name| name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .map(|name| format!("{collection}/{name}"))
            .collect();
        keys.sort();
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
    use std::sync::atomic::Ordering;

    use efema_proto::{Epoch, chain};

    use super::stand::*;
    use super::*;

    #[test]
    fn the_pause_before_a_locked_name_grows_to_half_a_second() {
        let pauses: Vec<Duration> = (1..=40).map(pause).collect();
        assert!(pauses.iter().all(|p| *p >= Duration::from_millis(20) && *p <= Duration::from_secs(1)), "{pauses:?}");
        assert!(pause(1) <= Duration::from_millis(40) && pause(40) >= Duration::from_millis(320));
    }

    /// A small server with several devices at once holds a name for longer
    /// than one request of its own takes: seconds, and the batch still lands.
    /// One that never lets go is not waited for without end.
    #[tokio::test]
    async fn a_name_locked_for_seconds_is_waited_for() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        *stand.locked.lock().unwrap() = Some((|asked| asked.starts_with("PUT "), Duration::from_secs(6)));
        let began = Instant::now();
        Streams::new(share(&base, LONG)).append(&NOTES, &one("late")).await.unwrap();
        assert!(began.elapsed() >= Duration::from_secs(6), "{:?}", began.elapsed());
        const { assert!(LOCKED_FOR.as_secs() < crate::STALL.as_secs()) };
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

    /// The start of a batch tells what it is, however long it is - on a
    /// server that sends a part of a file, and on one that sends it whole.
    #[tokio::test]
    async fn a_look_at_a_batch_takes_no_more_than_its_start() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let share = share(&base, LONG);
        let batch = |first: u64| {
            let entries = vec![vec![7; if first % 2 == 1 { 9 } else { 70_000 }]];
            let batch = Batch { epoch: Epoch(1), entries, stream: None, first: None };
            layout::Stored { first, previous: chain::genesis(&FLAT.id), batch }
        };
        for (of, first) in [(FOLDERS, 1), (FOLDERS, 2), (FLAT, 11), (FLAT, 12)] {
            let object = Once::Batch(&NOTES, of, first);
            assert!(made(share.create(object, batch(first).encode(of.layout), None).await));
        }
        let glance = async |of: layout::Laid, first: u64| {
            let key = Once::Batch(&NOTES, of, first).key();
            match share.glance(&key, of.layout, first).await.unwrap() {
                Glance::Missing => "missing",
                Glance::Whole(object) => {
                    assert_eq!(layout::Stored::decode(&object.body, of.layout).unwrap(), batch(first));
                    "whole"
                }
                Glance::Summary(summary) => {
                    assert_eq!(summary, batch(first).summary());
                    "summary"
                }
            }
        };
        assert_eq!(glance(FOLDERS, 1).await, "whole", "it is shorter than what is asked for");
        assert_eq!(glance(FOLDERS, 2).await, "summary");
        assert_eq!(glance(FOLDERS, 3).await, "missing");
        assert_eq!(glance(FLAT, 11).await, "whole");
        assert_eq!(glance(FLAT, 12).await, "whole", "layout 1 does not start with a summary");
        stand.whole.store(true, Ordering::Relaxed);
        assert_eq!(glance(FOLDERS, 2).await, "whole");
    }

    /// A share that takes no writes from anyone, and says it of a new folder
    /// as it would of one that is there.
    #[tokio::test]
    async fn a_share_that_takes_no_writes_is_one_that_only_reads() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let device = || Streams::new(share(&base, LONG));
        device().append(&NOTES, &one("for everyone")).await.unwrap();
        stand.read_only.store(true, Ordering::Relaxed);
        assert!(!device().limits().await.unwrap().write);
        let refused = device().append(&NOTES, &one("mine")).await.unwrap_err();
        assert!(
            matches!(&refused, TransportError::Refused { problem, .. } if problem.code == ProblemCode::Forbidden),
            "{refused:?}"
        );
        assert_eq!(device().read(&NOTES, None, 10).await.unwrap().entries.len(), 1);
    }

    /// A proxy that lost the answer to a request sends it again, and the
    /// folder is there: it is the device's own, and not a refusal.
    #[tokio::test]
    async fn a_new_folder_that_is_there_already_is_ones_own() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        *stand.repeated.lock().unwrap() = Some(|asked| asked.starts_with("MKCOL .efema-temp/"));
        let device = Streams::new(share(&base, LONG));
        device.append(&NOTES, &one("mine")).await.unwrap();
        assert_eq!(device.read(&NOTES, None, 10).await.unwrap().entries.len(), 1);
        assert!(stand.asked(|asked| asked.starts_with("MKCOL .efema-temp/")) > 0);
    }

    /// Whoever runs the share put one batch over another: it is not taken
    /// for the one that belongs there, read whole or from its start.
    #[tokio::test]
    async fn a_batch_at_a_place_it_was_not_written_for_is_not_believed() {
        for len in [9, 70_000] {
            let (stand, base) = Stand::start(Duration::ZERO).await;
            let device = || Streams::new(share(&base, LONG));
            let batch = |byte: u8| one(vec![byte; len]);
            let here = device();
            let id = here.append(&NOTES, &batch(1)).await.unwrap().stream;
            for byte in 2..=4 {
                here.append(&NOTES, &batch(byte)).await.unwrap();
            }
            let of = layout::Laid { id, layout: Layout::Folders };
            let body = |first: u64| format!("{}/{}", Once::Batch(&NOTES, of, first).key(), layout::BODY);
            {
                let mut things = stand.things.lock().unwrap();
                let third = things[&body(3)].clone();
                things.insert(body(4), third);
            }
            let refused = device().read(&NOTES, None, 100).await.unwrap_err();
            assert!(refused.to_string().contains("holds a batch that starts at 3"), "{refused}");
        }
    }

    fn one(text: impl Into<Vec<u8>>) -> Batch {
        Batch { epoch: Epoch(1), entries: vec![text.into()], stream: None, first: None }
    }

    /// Puts the record of a stream into the stand, laid out as `format`.
    fn recorded(stand: &Stand, format: u32) {
        let record = layout::Record { id: FLAT.id, format };
        let mut things = stand.things.lock().unwrap();
        things.insert(layout::record(&NOTES), None);
        things.insert(format!("{}/{}", layout::record(&NOTES), layout::BODY), Some(efema_proto::wire::encode(&record)));
    }

    /// A stream stays in the layout it was made in: beside a release that
    /// knows no other, nothing else would do.
    #[tokio::test]
    async fn a_stream_in_layout_1_is_written_and_read_in_it() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        recorded(&stand, 1);
        let device = || Streams::new(share(&base, LONG));
        let here = device();
        for first in 1..=6 {
            let written = here.append(&NOTES, &one(format!("entry {first}"))).await.unwrap();
            assert_eq!((written.stream, written.first, written.repeated), (FLAT.id, first, false));
            let key = Once::Batch(&NOTES, FLAT, first).key();
            let body = stand.things.lock().unwrap()[&format!("{key}/{}", layout::BODY)].clone().unwrap();
            assert!(layout::Stored::decode(&body, Layout::Flat).is_ok(), "{key}");
        }
        let page = device().read(&NOTES, None, 4).await.unwrap();
        assert_eq!((page.head, page.entries.len()), (6, 4));
        let rest = device().read(&NOTES, page.cursor().as_ref(), 100).await.unwrap();
        assert_eq!(rest.entries.iter().map(|entry| entry.seq).collect::<Vec<_>>(), [5, 6]);
        assert!(device().append(&NOTES, &one("entry 2")).await.unwrap().repeated);
    }

    #[tokio::test]
    async fn a_layout_this_release_does_not_know_is_not_read() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        recorded(&stand, 3);
        let refused = Streams::new(share(&base, LONG)).read(&NOTES, None, 1).await.unwrap_err();
        assert!(matches!(&refused, TransportError::NewerFormat { version: 3, .. }), "{refused:?}");
        recorded(&stand, 0);
        let refused = Streams::new(share(&base, LONG)).read(&NOTES, None, 1).await.unwrap_err();
        assert!(matches!(&refused, TransportError::NotProtocol { .. }), "{refused:?}");
    }

    /// A device a few batches behind finds the head by looking at the places
    /// after the one it knows; one further behind asks for listings, and so
    /// does one that knows nothing.
    #[tokio::test]
    async fn a_device_a_little_behind_asks_for_no_listing() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let (here, there) = (Streams::new(share(&base, LONG)), Streams::new(share(&base, LONG)));
        let batches = |asked: &str| asked.starts_with("PROPFIND ") && asked.contains("/b");
        let mut head = here.append(&NOTES, &one("first")).await.unwrap().last;
        here.read(&NOTES, None, 1).await.unwrap();
        for (behind, listings) in [(0, 0), (1, 0), (3, 0), (4, 4), (9, 4)] {
            for _ in 0..behind {
                head = there.append(&NOTES, &one(format!("entry {head}"))).await.unwrap().last;
            }
            let before = stand.asked(batches);
            assert_eq!(here.read(&NOTES, None, 1).await.unwrap().head, head, "{behind} behind");
            assert_eq!(stand.asked(batches) - before, listings, "{behind} behind");
        }
        let before = stand.asked(batches);
        assert_eq!(Streams::new(share(&base, LONG)).read(&NOTES, None, 1).await.unwrap().head, head);
        assert_eq!(stand.asked(batches) - before, 4, "knowing nothing");
    }

    /// Each server has its own refusal for a file with no folder to go in, so
    /// none is asked for: the folder is made first.
    #[tokio::test]
    async fn an_offer_is_written_into_a_folder_that_is_there() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let offer = |n: u32| format!("notes/{ID}/o/k/{n}");
        share(&base, LONG).offer(&offer(1)).await.unwrap();
        share(&base, LONG).offer(&offer(2)).await.unwrap();
        assert!(stand.has(&offer(1)) && stand.has(&offer(2)));
        assert_eq!(stand.asked(|asked| asked.starts_with("PUT ")), 2);
    }

    /// Batches that each start a folder of their own: after the first, none
    /// is refused for want of one.
    #[tokio::test]
    async fn the_folder_of_the_next_batch_is_made_before_it_is_moved_there() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let share = share(&base, LONG);
        let batch = |first: u64| Once::Batch(&NOTES, FOLDERS, first);
        assert!(made(share.create(batch(1), b"1".to_vec(), None).await));
        let moves = || stand.asked(|asked| asked.starts_with("MOVE "));
        for first in [101, 201, 10_201, 10_202] {
            let before = moves();
            assert!(made(share.create(batch(first), b"x".to_vec(), None).await));
            assert_eq!(moves() - before, 2, "to {}", batch(first).key());
            assert!(stand.has(&batch(first).key()));
        }
    }

    /// The first key after another, folder by folder: across an empty folder,
    /// past the end of one, and past what is not a name efema writes.
    #[tokio::test]
    async fn a_listing_looks_into_as_few_folders_as_tell() {
        let (stand, base) = Stand::start(Duration::ZERO).await;
        let share = share(&base, LONG);
        let key = |first: u64| Once::Batch(&NOTES, FOLDERS, first).key();
        for first in [1, 2, 60, 150, 20_000] {
            assert!(made(share.create(Once::Batch(&NOTES, FOLDERS, first), b"x".to_vec(), None).await));
        }
        // A folder made for a batch that never came, and what a system that
        // shows the share to people leaves behind.
        share.make(parent(&key(20_100)).unwrap()).await.unwrap();
        for stray in [".DS_Store", "99999999999999/@eaDir", "99999999999999/97/Thumbs.db"] {
            stand.things.lock().unwrap().insert(format!("notes/{ID}/b/{stray}"), None);
        }
        let batches = format!("notes/{ID}/b/");
        let first_after = async |after: Option<u64>| {
            let before = stand.asked(|asked| asked.starts_with("PROPFIND "));
            let after = after.map(key);
            let found = share.list(&batches, Layout::Folders.depth(), after.as_deref(), Some(1)).await.unwrap().pop();
            (found, stand.asked(|asked| asked.starts_with("PROPFIND ")) - before)
        };
        assert_eq!(first_after(None).await, (Some(key(20_000)), 5), "the newest, behind an empty folder");
        assert_eq!(first_after(Some(20_000)).await, (Some(key(150)), 6));
        assert_eq!(first_after(Some(150)).await, (Some(key(60)), 5));
        assert_eq!(first_after(Some(60)).await, (Some(key(2)), 4));
        assert_eq!(first_after(Some(2)).await, (Some(key(1)), 4));
        assert_eq!(first_after(Some(1)).await.0, None);
        assert_eq!(
            share.list(&batches, Layout::Folders.depth(), None, None).await.unwrap(),
            [20_000, 150, 60, 2, 1].map(key)
        );
        assert_eq!(share.list("notes/none/b/", 4, None, Some(1)).await.unwrap(), Vec::<String>::new());
    }
}
