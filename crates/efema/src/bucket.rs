//! The transport to an S3 bucket: sync with no server of one's own.
//!
//! A bucket is a relay with nobody running it. Every device writes there and
//! reads from there, and what keeps a stream in one order for all of them is
//! the one thing S3 does atomically: creating an object only if there is
//! none under its key. The layout that rests on it is the store's, the same
//! on a WebDAV share; this is how a bucket keeps it.

mod credentials;
pub(crate) mod sign;

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use efema_proto::wire::{Batch, Heads, Limits, Page, ProblemCode, Watch, Written};
use efema_proto::{Cursor, StreamName};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, StatusCode};

use crate::http::Http;
use crate::relay::{InvalidUrl, address};
use crate::store::layout::{Layout, Once, Summary};
use crate::store::{self, Answer, Created, Glance, Object, Store, Streams, problem, xml};
use crate::transport::{Transport, TransportError};
pub use credentials::{Credentials, CredentialsProvider};
use credentials::{Held, Keeper, ProviderError};

/// How many times a creation is tried again when S3 says another one of the
/// same object is under way (`409 ConditionalRequestConflict`).
const CONFLICTS: u32 = 8;

/// How many times a listing is read when it shows an object half made:
/// pauses of 20 ms more each time, some 0.6 s in all.
const HALF_MADE: u32 = 8;

/// A bucket of S3 - Amazon's, or any service that speaks its protocol
/// (Cloudflare R2, MinIO, and others) - with the credentials its owner
/// handed out: [`Credentials`] held for good, or a [`CredentialsProvider`]
/// that hands out ones that last an hour, which the bucket asks again
/// before they run out. Streams live in it as objects, sealed like on a
/// relay: the bucket's owner sees names, sizes and times, and none of what
/// was written.
///
/// The bucket must refuse to create an object that is already there
/// (`If-None-Match: *`) and show a write to every read after it. Amazon S3
/// does, and so do MinIO, SeaweedFS, RustFS and Versity's gateway, which
/// efema's tests run against; Garage does not. Before its first write a
/// `Bucket` checks the first by creating an object twice, and refuses to
/// write to a bucket that lets the second through - a stream there would
/// fork without a word. The services checked, and how they differ, are in
/// [the guide](https://lacodda.github.io/efema/guides/without-a-server/#services-checked).
///
/// Nothing in a bucket wakes a device that waits: a wait looks again every
/// [`Bucket::POLL`].
///
/// `url` is the bucket's own address, in whichever of the two forms the
/// service gives: `https://<bucket>.s3.<region>.amazonaws.com`, or the
/// service's address with the bucket as the path,
/// `https://<account>.r2.cloudflarestorage.com/<bucket>`. On this machine they
/// are `http://<bucket>.localhost:9000` and `http://127.0.0.1:9000/<bucket>`:
/// `localhost` and every name under it are this machine, and no resolver is
/// asked. `region` is the
/// bucket's region: R2 takes `auto`, MinIO `us-east-1` unless set
/// otherwise.
///
/// One bucket holds the streams of several apps or people under prefixes of
/// their own - [`Bucket::within`] - each with credentials that reach only
/// its prefix.
///
/// ```
/// use efema::{Bucket, Credentials};
///
/// let credentials = Credentials::new("AKIDEXAMPLE", "not a real secret");
/// let bucket = Bucket::new("https://notes.s3.eu-central-1.amazonaws.com/", "eu-central-1", credentials.clone())?;
/// assert_eq!(bucket.to_string(), "https://notes.s3.eu-central-1.amazonaws.com");
/// assert!(Bucket::new("http://192.0.2.1:9000/notes", "us-east-1", credentials.clone()).is_err());
/// assert!(Bucket::new("http://127.0.0.1:9000/notes", "us-east-1", credentials).is_ok());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct Bucket(Arc<Streams<S3>>);

/// A bucket as a [`Store`]: signed requests to its objects.
pub(crate) struct S3 {
    /// `scheme://host[:port]`.
    origin: String,
    /// The bucket's path on the origin: empty for a bucket of its own host.
    path: String,
    /// What every key efema writes starts with: empty, or a prefix with its
    /// `/`.
    prefix: String,
    /// The host as a request names it, port and all.
    host: String,
    region: String,
    /// Shared with every prefix of the bucket.
    credentials: Arc<Keeper>,
    http: Http,
}

/// The code S3 refused with, if the answer is a refusal that says.
fn code(answer: &Answer) -> Option<String> {
    xml::first(std::str::from_utf8(&answer.body).unwrap_or_default(), "Code")
}

/// Whether the bucket refused the credentials a request was signed with,
/// rather than what they were used for: a code that says so - or, where a
/// refusal has no body to say anything, as to `HEAD`, the status alone - or
/// a refusal of their session token in other words.
fn refuses_credentials(answer: &Answer, credentials: &Credentials) -> bool {
    let said = match code(answer) {
        Some(code) => not_taken(&code),
        None => answer.body.is_empty() && matches!(answer.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
    };
    said || refuses_token(answer, credentials)
}

/// Whether `answer` refuses the session token of `credentials` as a request
/// that is not valid: `400 InvalidRequest`, or a bare `400` to `HEAD` -
/// RustFS's answer to a token it does not take. The requests efema sends are
/// ones every service takes with credentials held for good, so what is not
/// valid in one that carried a token is the token.
fn refuses_token(answer: &Answer, credentials: &Credentials) -> bool {
    credentials.token().is_some()
        && answer.status == StatusCode::BAD_REQUEST
        && match code(answer) {
            Some(code) => code == "InvalidRequest",
            None => answer.body.is_empty(),
        }
}

/// Whether `code` is S3 refusing the credentials a request was signed with:
/// unknown, run out, revoked, or not the ones that made the signature.
fn not_taken(code: &str) -> bool {
    matches!(
        code,
        "InvalidAccessKeyId"
            | "SignatureDoesNotMatch"
            | "RequestTimeTooSkewed"
            | "ExpiredToken"
            | "InvalidToken"
            | "InvalidTokenId"
            | "TokenRefreshRequired"
    )
}

impl Bucket {
    /// How often a wait looks at the bucket again.
    pub const POLL: Duration = store::POLL;

    /// The bucket at `url`, in `region`, reached with `credentials` -
    /// [`Credentials`], or what hands them out: `https://`, or `http://` to
    /// this machine.
    ///
    /// # Errors
    ///
    /// [`InvalidUrl`] when `url` is not an HTTP address, is plain HTTP to
    /// another machine, or `region` is not a region's name.
    pub fn new(url: &str, region: &str, credentials: impl CredentialsProvider) -> Result<Self, InvalidUrl> {
        const WHAT: &str = "a bucket address";
        let parsed = address(url, WHAT)?;
        if region.is_empty() || !region.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(InvalidUrl::new(url, WHAT, &format!("`{region}` is not a region: letters, digits and '-'")));
        }
        let host = match (parsed.host_str(), parsed.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_string(),
            (None, _) => unreachable!("an address has a host"),
        };
        // A signature names its host: an answer that sends the request
        // elsewhere is a refusal to read, not an address to follow.
        let http = Http::new(&parsed, |client| client.redirect(reqwest::redirect::Policy::none()))
            .map_err(|e| InvalidUrl::new(url, WHAT, &e.to_string()))?;
        Ok(Self(Arc::new(Streams::new(S3 {
            origin: format!("{}://{host}", parsed.scheme()),
            path: parsed.path().trim_end_matches('/').to_string(),
            prefix: String::new(),
            host,
            region: region.to_string(),
            credentials: Arc::new(Keeper::new(credentials)),
            http,
        }))))
    }

    /// The same bucket, with efema's objects under `prefix` - `apps/notes`
    /// keeps a stream `todo` at `apps/notes/todo/...` - rather than at its
    /// root. Each part between slashes is letters, digits, `-`, `_` and
    /// `.`, and not `.` or `..`; a `/` at the end is the same prefix.
    ///
    /// ```
    /// use efema::{Bucket, Credentials};
    ///
    /// let credentials = Credentials::new("AKIDEXAMPLE", "not a real secret");
    /// let bucket = Bucket::new("https://s3.example.com/shared", "us-east-1", credentials)?;
    /// let notes = bucket.clone().within("apps/notes/")?;
    /// assert_eq!(notes.to_string(), "https://s3.example.com/shared/apps/notes");
    /// assert!(bucket.clone().within("apps//notes").is_err());
    /// assert!(bucket.within("../notes").is_err());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`InvalidUrl`] when `prefix` is not a prefix as above.
    pub fn within(self, prefix: &str) -> Result<Self, InvalidUrl> {
        const WHAT: &str = "a prefix in a bucket";
        let trimmed = prefix.strip_suffix('/').unwrap_or(prefix);
        let part = |part: &str| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        if !trimmed.split('/').all(part) {
            return Err(InvalidUrl::new(
                prefix,
                WHAT,
                "parts between slashes are letters, digits, '-', '_' and '.', and none is empty, '.' or '..'",
            ));
        }
        let s3 = &self.0.store;
        // What was learnt of the bucket was learnt of its root: the prefix is
        // probed, and read, on its own.
        Ok(Self(Arc::new(Streams::new(S3 {
            origin: s3.origin.clone(),
            path: s3.path.clone(),
            prefix: format!("{}{trimmed}/", s3.prefix),
            host: s3.host.clone(),
            region: s3.region.clone(),
            // One provider, asked once for the bucket and all its prefixes.
            credentials: s3.credentials.clone(),
            http: s3.http.clone(),
        }))))
    }
}

impl S3 {
    /// Sends a signed request - to the object `key`, or to the bucket - and
    /// reads the answer whole, giving up once nothing has moved for
    /// [`STALL`](crate::STALL). Signed with the credentials held; refused
    /// as signed with credentials the bucket does not take, it is sent once
    /// more if the provider hands out other ones. A session token refused in
    /// other words than S3's for it is said as the refusal it is. A bare
    /// `403` to a `HEAD` is left to [`S3::object`]: it may say either.
    async fn call(
        &self,
        method: Method,
        key: Option<&str>,
        query: &[(&str, &str)],
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    ) -> Result<Answer, TransportError> {
        let body = body.map(Bytes::from);
        let head = method == Method::HEAD;
        let held = self.credentials.current(SystemTime::now()).await.map_err(|e| self.no_credentials(e))?;
        let answer = self.signed(&held, method.clone(), key, query, headers.clone(), body.clone()).await?;
        let unsaid = head && answer.status == StatusCode::FORBIDDEN;
        if unsaid || !refuses_credentials(&answer, &held.credentials) {
            return Ok(answer);
        }
        let (answer, held) = match self.credentials.instead_of(&held).await.map_err(|e| self.no_credentials(e))? {
            Some(other) => (self.signed(&other, method, key, query, headers, body).await?, other),
            None => (answer, held),
        };
        if refuses_token(&answer, &held.credentials) {
            let text = std::str::from_utf8(&answer.body).unwrap_or_default();
            let message = xml::first(text, "Message").unwrap_or_else(|| "the bucket refused the session token".into());
            let refusal = problem(ProblemCode::Unauthorized, message);
            return Err(TransportError::Refused { at: self.base(), problem: Box::new(refusal) });
        }
        Ok(answer)
    }

    /// Sends a request signed with `held`, and reads the answer whole.
    async fn signed(
        &self,
        held: &Held,
        method: Method,
        key: Option<&str>,
        query: &[(&str, &str)],
        mut headers: Vec<(String, String)>,
        body: Option<Bytes>,
    ) -> Result<Answer, TransportError> {
        let credentials = &*held.credentials;
        let path = match key {
            Some(key) => format!("{}/{}", self.path, sign::encode(&format!("{}{key}", self.prefix), true)),
            None if self.path.is_empty() => "/".to_string(),
            None => self.path.clone(),
        };
        let query = sign::query(query);
        let payload = body.as_deref().map_or_else(|| sign::EMPTY_PAYLOAD.to_string(), sign::payload_hash);
        let stamp = sign::Stamp::at(SystemTime::now());
        headers.push(("x-amz-date".to_string(), stamp.time.clone()));
        headers.push(("x-amz-content-sha256".to_string(), payload.clone()));
        headers.push(("host".to_string(), self.host.clone()));
        if let Some(token) = credentials.token() {
            headers.push((sign::TOKEN.to_string(), token.to_string()));
        }
        let signed = sign::authorization(
            credentials,
            &self.region,
            &stamp,
            &sign::Request {
                method: method.as_str(),
                path: &path,
                query: &query,
                headers: &headers,
                payload: &payload,
            },
        );
        let url =
            if query.is_empty() { format!("{}{path}", self.origin) } else { format!("{}{path}?{query}", self.origin) };

        let mut request = self.http.request(method, url);
        for (name, value) in headers.iter().filter(|(name, _)| name != "host") {
            let mut value = HeaderValue::from_str(value).map_err(|_| match name.as_str() {
                sign::TOKEN => self.no_credentials("the session token is not text a header carries".into()),
                _ => self.not_protocol(format!("{name} is not text a header carries")),
            })?;
            value.set_sensitive(name == sign::TOKEN);
            request = request.header(name, value);
        }
        let mut authorization = HeaderValue::from_str(&signed).expect("a signature is printable ASCII");
        authorization.set_sensitive(true);
        request = request.header(AUTHORIZATION, authorization);
        store::exchange(&self.http, request, body, &self.base()).await
    }

    fn no_credentials(&self, source: ProviderError) -> TransportError {
        TransportError::Credentials { at: self.base(), source }
    }

    fn not_protocol(&self, reason: String) -> TransportError {
        TransportError::NotProtocol { at: self.base(), reason }
    }

    /// What an answer that is not a success says, in the protocol's terms.
    fn refused(&self, answer: &Answer) -> TransportError {
        let text = std::str::from_utf8(&answer.body).unwrap_or_default();
        let code = code(answer);
        let message = xml::first(text, "Message").unwrap_or_else(|| format!("{} from the bucket", answer.status));
        let status = answer.status;
        let ours = match code.as_deref() {
            Some("NoSuchBucket") => ProblemCode::NotFound,
            Some(code) if not_taken(code) => ProblemCode::Unauthorized,
            Some("AccessDenied" | "AllAccessDisabled") => ProblemCode::Forbidden,
            Some("SlowDown" | "TooManyRequests") => ProblemCode::RateLimited,
            Some(other) if !status.is_server_error() => ProblemCode::Other(other.to_string()),
            _ if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE => {
                ProblemCode::RateLimited
            }
            _ if status.is_server_error() => ProblemCode::Internal,
            _ if status == StatusCode::UNAUTHORIZED => ProblemCode::Unauthorized,
            _ if status == StatusCode::FORBIDDEN => ProblemCode::Forbidden,
            _ => return self.not_protocol(format!("a {status} answer that is not S3's")),
        };
        let mut problem = problem(ours, message);
        if problem.code == ProblemCode::RateLimited {
            problem.retry = Some(1);
        }
        TransportError::Refused { at: self.base(), problem: Box::new(problem) }
    }

    /// The object under `key` - its headers only, for `HEAD` - or `None`
    /// when there is none.
    ///
    /// S3 says an object is missing only to credentials that may list the
    /// whole bucket. To others it answers `403 AccessDenied`, as for an
    /// object they may not read - to `HEAD` without the words, and so as it
    /// answers credentials that ran out. A listing of that one key, which
    /// credentials to a prefix may ask for, tells the three apart: it is
    /// refused, or shows the key, or does not.
    async fn object(&self, method: Method, key: &str) -> Result<Option<Answer>, TransportError> {
        let head = method == Method::HEAD;
        let mut answer = self.call(method.clone(), Some(key), &[], Vec::new(), None).await?;
        if answer.status == StatusCode::FORBIDDEN && (head || code(&answer).as_deref() == Some("AccessDenied")) {
            match self.listing(key, None, Some(1)).await {
                Ok(found) if found.iter().all(|found| found != key) => return Ok(None),
                // The listing may have brought credentials that did not run
                // out.
                Ok(_) if head => answer = self.call(method, Some(key), &[], Vec::new(), None).await?,
                Err(refused) if head => return Err(refused),
                Ok(_) | Err(TransportError::Refused { .. }) => {}
                Err(failed) => return Err(failed),
            }
        }
        if answer.status.is_success() {
            return Ok(Some(answer));
        }
        // An answer to HEAD has no body to say which thing is missing; a
        // missing bucket shows on the GETs every read and wait begins with.
        let missing = answer.status == StatusCode::NOT_FOUND && (head || code(&answer).as_deref() == Some("NoSuchKey"));
        if missing { Ok(None) } else { Err(self.refused(&answer)) }
    }

    /// One `ListObjectsV2`, page by page, as the bucket answers it.
    async fn listing(
        &self,
        prefix: &str,
        after: Option<&str>,
        max: Option<usize>,
    ) -> Result<Vec<String>, TransportError> {
        let mut keys = Vec::new();
        let mut token: Option<String> = None;
        let full = format!("{}{prefix}", self.prefix);
        let after = after.map(|after| format!("{}{after}", self.prefix));
        loop {
            let want = max.map_or(1000, |max| (max - keys.len()).min(1000)).to_string();
            let mut query = vec![("list-type", "2"), ("prefix", full.as_str()), ("max-keys", want.as_str())];
            if let Some(after) = &after {
                query.push(("start-after", after.as_str()));
            }
            if let Some(token) = &token {
                query.push(("continuation-token", token.as_str()));
            }
            let answer = self.call(Method::GET, None, &query, Vec::new(), None).await?;
            if !answer.status.is_success() {
                return Err(self.refused(&answer));
            }
            let text = std::str::from_utf8(&answer.body)
                .map_err(|_| self.not_protocol("a listing that is not text".to_string()))?;
            let found =
                xml::all(text, "Key").ok_or_else(|| self.not_protocol("a listing that does not read".into()))?;
            if let Some(stray) = found.iter().find(|key| !key.starts_with(&full)) {
                return Err(self.not_protocol(format!("a listing of {full} with {stray} in it")));
            }
            keys.extend(found.into_iter().map(|key| key[self.prefix.len()..].to_string()));
            let more = xml::first(text, "IsTruncated").as_deref() == Some("true");
            if !more || max.is_some_and(|max| keys.len() >= max) {
                return Ok(keys);
            }
            token = Some(
                xml::first(text, "NextContinuationToken")
                    .ok_or_else(|| self.not_protocol("a listing that goes on and says not where".into()))?,
            );
        }
    }

    /// A `PUT` with `If-None-Match: *`, and `headers`.
    async fn create_with(
        &self,
        key: &str,
        body: Vec<u8>,
        mut headers: Vec<(String, String)>,
    ) -> Result<Created, TransportError> {
        headers.push(("if-none-match".to_string(), "*".to_string()));
        for attempt in 1..=CONFLICTS {
            let answer = self.call(Method::PUT, Some(key), &[], headers.clone(), Some(body.clone())).await?;
            match answer.status {
                status if status.is_success() => return Ok(Created::Made),
                StatusCode::PRECONDITION_FAILED => return Ok(Created::Taken),
                // Another creation of the same key is under way: one of the
                // two will have it, and the next try learns which.
                StatusCode::CONFLICT => tokio::time::sleep(Duration::from_millis(50 * u64::from(attempt))).await,
                _ => return Err(self.refused(&answer)),
            }
        }
        let refusal =
            problem(ProblemCode::RateLimited, format!("{key} was being created by someone else {CONFLICTS} times"));
        Err(TransportError::Refused { at: self.base(), problem: Box::new(refusal) })
    }
}

impl Store for S3 {
    const NAME: &'static str = "bucket";
    const CONDITION: &'static str = "If-None-Match";
    const LAYOUT: Layout = Layout::Flat;

    fn base(&self) -> String {
        let prefix = self.prefix.trim_end_matches('/');
        if prefix.is_empty() {
            format!("{}{}", self.origin, self.path)
        } else {
            format!("{}{}/{prefix}", self.origin, self.path)
        }
    }

    async fn get(&self, key: &str) -> Result<Option<Object>, TransportError> {
        Ok(self.object(Method::GET, key).await?.map(|answer| Object { body: answer.body, kept: Some(answer.headers) }))
    }

    /// The batch's summary from its object's metadata - a `HEAD`.
    async fn glance(&self, key: &str, _layout: Layout, first: u64) -> Result<Glance, TransportError> {
        let Some(answer) = self.object(Method::HEAD, key).await? else {
            return Ok(Glance::Missing);
        };
        let summary = Summary::from_headers(first, |name| answer.header(name)).ok_or_else(|| {
            self.not_protocol(format!("{key} is not a batch: its metadata does not say where it ends"))
        })?;
        Ok(Glance::Summary(summary))
    }

    async fn offer(&self, key: &str) -> Result<(), TransportError> {
        let answer = self.call(Method::PUT, Some(key), &[], Vec::new(), Some(Vec::new())).await?;
        if answer.status.is_success() { Ok(()) } else { Err(self.refused(&answer)) }
    }

    /// The batch's summary goes into its metadata.
    async fn create(
        &self,
        object: Once<'_>,
        body: Vec<u8>,
        summary: Option<Summary>,
    ) -> Result<Created, TransportError> {
        self.create_with(&object.key(), body, summary.map(|summary| summary.headers()).unwrap_or_default()).await
    }

    async fn create_bare(&self, key: &str, body: Vec<u8>) -> Result<Created, TransportError> {
        self.create_with(key, body, Vec::new()).await
    }

    /// `ListObjectsV2`. Keys here are below the bucket's own prefix, which
    /// the listing adds and takes away.
    ///
    /// A listing that shows a key as [`half_made`] knows it is read again
    /// after a pause, and again, until the object is whole; skipping the key
    /// instead could miss a batch's offer, and so write the batch twice. One
    /// that stays is no layout of efema's.
    async fn list(
        &self,
        prefix: &str,
        _depth: usize,
        after: Option<&str>,
        max: Option<usize>,
    ) -> Result<Vec<String>, TransportError> {
        for attempt in 1..=HALF_MADE {
            let keys = self.listing(prefix, after, max).await?;
            let Some(half) = keys.iter().find(|key| half_made(key)) else {
                return Ok(keys);
            };
            if attempt == HALF_MADE {
                return Err(self.not_protocol(format!(
                    "a listing of {}{prefix} with {}{half} in it, which is no object efema writes",
                    self.prefix, self.prefix
                )));
            }
            tokio::time::sleep(Duration::from_millis(20 * u64::from(attempt))).await;
        }
        unreachable!("the last attempt returns")
    }
}

/// Whether a listing that shows `key` caught an object while it was being
/// written. RustFS lists one as its key with a `/` at the end; Versity's
/// gateway lists the file it is about to move into the object's place, a
/// name that starts with a dot beside it. The last part of every key efema
/// lists is digits.
fn half_made(key: &str) -> bool {
    let name = key.rsplit('/').next().unwrap_or(key);
    name.is_empty() || name.starts_with('.')
}

impl fmt::Display for Bucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.store.base())
    }
}

impl fmt::Debug for Bucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bucket({}, {:?})", self.0.store.base(), self.0.store.credentials)
    }
}

impl Transport for Bucket {
    fn describe(&self) -> String {
        self.0.store.base()
    }

    /// The protocol's defaults, with no quota and nothing counted - and
    /// whether the credentials write, learnt by creating the probe object.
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
    use std::sync::Mutex;

    use super::*;

    fn credentials() -> Credentials {
        Credentials::new("AKIDEXAMPLE", "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY")
    }

    /// A bucket on this machine whose every listing is the next of `keys` -
    /// the last of them once they are all given - and the count of them.
    async fn listing(keys: &'static [&'static str]) -> (Bucket, Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let app = axum::Router::new().fallback(move || {
            let turn = counted.fetch_add(1, Ordering::SeqCst);
            let key = keys[turn.min(keys.len() - 1)];
            async move {
                format!("<ListBucketResult><Contents><Key>{key}</Key></Contents><IsTruncated>false</IsTruncated></ListBucketResult>")
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (Bucket::new(&format!("http://{addr}/notes"), "us-east-1", credentials()).unwrap(), asked)
    }

    /// Amazon S3 refuses a `PUT` that does not say how long its body is, one
    /// with nothing in it as well - and other services let it pass, so none
    /// of those the tests sync through shows it missing.
    #[tokio::test]
    async fn an_empty_object_says_that_it_is_empty() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bucket =
            Bucket::new(&format!("http://{}/notes", listener.local_addr().unwrap()), "us-east-1", credentials())
                .unwrap();
        let service = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await.unwrap();
            String::from_utf8(head).unwrap().to_ascii_lowercase()
        };
        let (made, head) = tokio::join!(bucket.0.store.offer("notes/o/1"), service);
        made.unwrap();
        assert!(head.starts_with("put ") && head.contains("\r\ncontent-length: 0\r\n"), "{head}");
        assert_eq!(head.matches("content-length").count(), 1, "{head}");
    }

    #[tokio::test]
    async fn a_listing_that_caught_an_object_half_made_is_read_again() {
        use std::sync::atomic::Ordering;
        let (bucket, asked) = listing(&["s/1/o/k/7/", "s/1/o/k/7/", "s/1/o/k/7"]).await;
        assert_eq!(bucket.0.store.list("s/1/o/k/", 1, None, None).await.unwrap(), ["s/1/o/k/7"]);
        assert_eq!(asked.load(Ordering::SeqCst), 3);

        let (bucket, asked) = listing(&["s/1/o/k/.7.sgwtmp.1796918999544543316", "s/1/o/k/7"]).await;
        assert_eq!(bucket.0.store.list("s/1/o/k/", 1, None, None).await.unwrap(), ["s/1/o/k/7"]);
        assert_eq!(asked.load(Ordering::SeqCst), 2);

        // One that stays is not taken for an object, nor left out.
        let (bucket, asked) = listing(&["s/1/o/k/7/"]).await;
        let refused = bucket.0.store.list("s/1/o/k/", 1, None, Some(1)).await.unwrap_err();
        assert!(
            matches!(&refused, TransportError::NotProtocol { reason, .. } if reason.contains("s/1/o/k/7/")),
            "{refused}"
        );
        assert_eq!(asked.load(Ordering::SeqCst), HALF_MADE as usize);
    }

    /// A bucket as Amazon S3 answers credentials that may list only under
    /// `apps/`: `apps/there` is there, `apps/closed` is and is not theirs
    /// to read, and of what is missing they hear what they hear of
    /// `apps/closed`. Credentials with the key `RANOUT` are refused as run
    /// out - to `HEAD` with a bare `403`, as everything is.
    async fn that_does_not_say_missing(credentials: impl CredentialsProvider) -> (Bucket, Arc<Mutex<Vec<String>>>) {
        use axum::response::IntoResponse;
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let seen = seen.clone();
            async move {
                let head = request.method() == axum::http::Method::HEAD;
                let key = request.uri().path().trim_start_matches("/notes").trim_start_matches('/').to_string();
                let query = request.uri().query().unwrap_or_default().to_string();
                let prefix = query.split('&').find_map(|part| part.strip_prefix("prefix=")).unwrap_or_default();
                let prefix = prefix.replace("%2F", "/");
                let what =
                    if key.is_empty() { format!("LIST {prefix}") } else { format!("{} {key}", request.method()) };
                seen.lock().unwrap().push(what);
                let refused = |code: &str| {
                    let body = format!("<Error><Code>{code}</Code><Message>{code}</Message></Error>");
                    (axum::http::StatusCode::FORBIDDEN, if head { String::new() } else { body }).into_response()
                };
                let signed = request.headers().get("authorization").unwrap().to_str().unwrap().to_string();
                match key.as_str() {
                    _ if signed.contains("RANOUT") => refused("ExpiredToken"),
                    "" if !prefix.starts_with("apps/") => refused("AccessDenied"),
                    "" => ["apps/closed", "apps/there"]
                        .iter()
                        .filter(|key| key.starts_with(&prefix))
                        .map(|key| format!("<Contents><Key>{key}</Key></Contents>"))
                        .collect::<String>()
                        .into_response(),
                    "apps/there" => "here".into_response(),
                    _ => refused("AccessDenied"),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (Bucket::new(&format!("http://{addr}/notes"), "us-east-1", credentials).unwrap(), asked)
    }

    /// A stream not begun yet, a place no batch has taken: to credentials
    /// held to a prefix both are "access denied".
    #[tokio::test]
    async fn an_object_that_is_missing_is_told_from_one_that_is_not_allowed() {
        for method in [Method::GET, Method::HEAD] {
            let (bucket, asked) = that_does_not_say_missing(credentials()).await;
            let s3 = &bucket.0.store;
            assert!(s3.object(method.clone(), "apps/there").await.unwrap().is_some(), "{method}");
            assert_eq!(*asked.lock().unwrap(), [format!("{method} apps/there")], "an object that is there costs one");

            assert!(s3.object(method.clone(), "apps/missing").await.unwrap().is_none(), "{method}");
            // A key that starts as another one does is not that one.
            assert!(s3.object(method.clone(), "apps/the").await.unwrap().is_none(), "{method}");
            for key in ["apps/closed", "elsewhere/missing"] {
                let refused = s3.object(method.clone(), key).await.map(|_| ()).unwrap_err();
                assert_eq!(refused.code(), Some(&ProblemCode::Forbidden), "{method} {key}: {refused}");
            }
        }
    }

    /// `HEAD` refuses credentials that ran out in the words it says "not
    /// yours" in: the listing asked next learns it, brings the next ones,
    /// and the object is asked for again with them.
    #[tokio::test]
    async fn a_bare_refusal_may_be_of_credentials_that_ran_out() {
        struct Turns(std::sync::atomic::AtomicUsize);
        impl CredentialsProvider for Turns {
            async fn credentials(&self) -> Result<Credentials, ProviderError> {
                let turn = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(Credentials::new(if turn == 0 { "RANOUT" } else { "AKIDEXAMPLE" }, "not a real secret"))
            }
        }
        let (bucket, asked) = that_does_not_say_missing(Turns(Default::default())).await;
        assert!(bucket.0.store.object(Method::HEAD, "apps/there").await.unwrap().is_some());
        let expected = ["HEAD apps/there", "LIST apps/there", "LIST apps/there", "HEAD apps/there"];
        assert_eq!(*asked.lock().unwrap(), expected);
    }

    #[test]
    fn a_bucket_is_named_by_its_own_address() {
        let virtual_host =
            Bucket::new("https://notes.s3.eu-central-1.amazonaws.com", "eu-central-1", credentials()).unwrap();
        let s3 = &virtual_host.0.store;
        assert_eq!((s3.path.as_str(), s3.host.as_str()), ("", "notes.s3.eu-central-1.amazonaws.com"));
        let path = Bucket::new("http://127.0.0.1:9000/notes/", "us-east-1", credentials()).unwrap();
        assert_eq!((path.0.store.path.as_str(), path.0.store.host.as_str()), ("/notes", "127.0.0.1:9000"));
        assert_eq!(path.describe(), "http://127.0.0.1:9000/notes");
        let within = path.clone().within("apps/one").unwrap().within("two/").unwrap();
        assert_eq!((within.0.store.path.as_str(), within.0.store.prefix.as_str()), ("/notes", "apps/one/two/"));
        assert_eq!(within.describe(), "http://127.0.0.1:9000/notes/apps/one/two");
        for wrong in ["", "/", "/apps", "apps//one", "apps/./one", "..", "apps/one//", "apps one", "apps/café"] {
            assert!(path.clone().within(wrong).is_err(), "{wrong:?} is taken as a prefix");
        }
        let ipv6 = Bucket::new("http://[::1]:9000/notes", "us-east-1", credentials()).unwrap();
        assert_eq!(ipv6.0.store.host, "[::1]:9000");
        for (url, region) in [
            ("http://s3.example.com/notes", "us-east-1"),
            ("https://s3.example.com/notes?versioning", "us-east-1"),
            ("https://s3.example.com/notes", ""),
            ("https://s3.example.com/notes", "eu central"),
            ("ftp://127.0.0.1/notes", "us-east-1"),
        ] {
            assert!(Bucket::new(url, region, credentials()).is_err(), "{url} in {region:?} is taken");
        }
    }

    #[tokio::test]
    async fn neither_the_secret_nor_the_token_is_in_what_a_bucket_prints() {
        let temporary = credentials().with_token("AQoDYXdzEJr-session-token");
        let bucket = Bucket::new("https://notes.example.com", "auto", temporary).unwrap();
        assert_eq!(format!("{bucket:?}"), "Bucket(https://notes.example.com, no credentials asked for yet)");
        let within = bucket.clone().within("apps/notes").unwrap();
        within.0.store.credentials.current(SystemTime::now()).await.unwrap();
        // What a prefix asked for, the bucket holds.
        let printed = format!("{bucket:?} {bucket} {within:?}");
        assert!(!printed.contains("EXAMPLEKEY") && !printed.contains("session-token"), "{printed}");
        assert_eq!(printed.matches("Credentials(AKIDEXAMPLE, with a session token)").count(), 2, "{printed}");
    }

    #[test]
    fn a_refusal_of_the_credentials_is_told_from_a_refusal_of_what_they_do() {
        let (held, temporary) = (credentials(), credentials().with_token("a-session-token"));
        let refuses = |answer: &Answer| {
            let (held, temporary) = (refuses_credentials(answer, &held), refuses_credentials(answer, &temporary));
            assert!(!held || temporary, "refused without a token, and not with one");
            (held, temporary)
        };
        let error = |code: &str| format!("<Error><Code>{code}</Code><Message>m</Message></Error>");
        for code in ["ExpiredToken", "InvalidTokenId", "InvalidToken", "InvalidAccessKeyId", "TokenRefreshRequired"] {
            assert_eq!(refuses(&answer(403, &error(code))), (true, true), "{code}");
            assert_eq!(refuses(&answer(400, &error(code))), (true, true), "{code}");
        }
        for code in ["AccessDenied", "NoSuchKey", "SlowDown", "PreconditionFailed", "InvalidArgument"] {
            assert_eq!(refuses(&answer(403, &error(code))), (false, false), "{code}");
            assert_eq!(refuses(&answer(400, &error(code))), (false, false), "{code}");
        }
        // An answer to HEAD says nothing but its status.
        assert_eq!(refuses(&answer(403, "")), (true, true));
        assert_eq!(refuses(&answer(401, "")), (true, true));
        for status in [200, 404, 412, 500, 503] {
            assert_eq!(refuses(&answer(status, "")), (false, false), "{status}");
        }
        assert_eq!(refuses(&answer(403, "<html>a proxy's own page</html>")), (false, false));
        // A request that is not valid, from one that carried a token, is a
        // refusal of the token - and only then.
        assert_eq!(refuses(&answer(400, &error("InvalidRequest"))), (false, true));
        assert_eq!(refuses(&answer(400, "")), (false, true));
        assert_eq!(refuses(&answer(403, &error("InvalidRequest"))), (false, false));
        assert_eq!(refuses(&answer(400, "<html>a proxy's own page</html>")), (false, false));
    }

    fn answer(status: u16, body: &str) -> Answer {
        Answer {
            status: StatusCode::from_u16(status).unwrap(),
            headers: reqwest::header::HeaderMap::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn refusal_code(bucket: &Bucket, status: u16, body: &str) -> Option<ProblemCode> {
        bucket.0.store.refused(&answer(status, body)).code().cloned()
    }

    #[test]
    fn a_refusal_of_s3_is_said_in_the_protocol() {
        let bucket = Bucket::new("https://notes.example.com", "auto", credentials()).unwrap();
        let code = |status, body: &str| refusal_code(&bucket, status, body);
        let error = |code: &str| format!("<Error><Code>{code}</Code><Message>m</Message></Error>");
        assert_eq!(code(403, &error("AccessDenied")), Some(ProblemCode::Forbidden));
        assert_eq!(code(403, &error("SignatureDoesNotMatch")), Some(ProblemCode::Unauthorized));
        assert_eq!(code(403, &error("InvalidAccessKeyId")), Some(ProblemCode::Unauthorized));
        assert_eq!(code(403, &error("RequestTimeTooSkewed")), Some(ProblemCode::Unauthorized));
        assert_eq!(code(400, &error("ExpiredToken")), Some(ProblemCode::Unauthorized));
        assert_eq!(code(403, &error("InvalidTokenId")), Some(ProblemCode::Unauthorized));
        assert_eq!(code(404, &error("NoSuchBucket")), Some(ProblemCode::NotFound));
        assert_eq!(code(503, &error("SlowDown")), Some(ProblemCode::RateLimited));
        assert_eq!(code(501, &error("NotImplemented")), Some(ProblemCode::Internal));
        assert_eq!(code(400, &error("InvalidArgument")), Some(ProblemCode::Other("InvalidArgument".into())));
        // An answer without a body, as to HEAD: the status says it.
        assert_eq!(code(403, ""), Some(ProblemCode::Forbidden));
        assert_eq!(code(500, ""), Some(ProblemCode::Internal));
        assert_eq!(code(429, ""), Some(ProblemCode::RateLimited));
        // Something that is not S3 at all.
        assert!(matches!(
            bucket.0.store.refused(&answer(418, "<html>teapot</html>")),
            TransportError::NotProtocol { .. }
        ));
        let TransportError::Refused { problem, .. } = bucket.0.store.refused(&answer(503, &error("SlowDown"))) else {
            panic!("a refusal");
        };
        assert_eq!(problem.retry, Some(1));
    }
}
