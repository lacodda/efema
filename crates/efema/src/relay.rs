//! The transport to an efema relay, over HTTP.

use std::fmt;
use std::time::Duration;

use efema_proto::wire::{self, Batch, Heads, Limits, Page, Problem, Watch, Written};
use efema_proto::{AccessKey, Cursor, MEDIA_TYPE, StreamName};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode, Url};

use crate::http::Http;
use crate::stall::{STALL, Upload};
use crate::transport::{Transport, TransportError};

/// An efema relay, reached over HTTPS - or over plain HTTP on this machine -
/// with an access key that opens one of its spaces.
///
/// A request takes as long as it keeps moving: a large batch going up a slow
/// network is waited for, and a connection on which nothing has moved for
/// [`STALL`](crate::STALL) is given up on as
/// [`TransportError::Stalled`] - what was being pushed stays on the device.
///
/// HTTPS is verified against the platform's trust store, so a relay behind a
/// proxy with a private certificate authority is trusted once that authority
/// is installed on the device. An Android app introduces itself to the
/// system first, with `efema::android::init`. Plain HTTP is for a relay on
/// the device itself: the key goes with every request, and over plain HTTP
/// across a network anyone on the way would read it. The relay refuses such
/// a request too; this refuses to send it.
///
/// ```
/// let key: efema::AccessKey = std::env::var("EFEMA_KEY")
///     .unwrap_or_else(|_| format!("efema_{}", "0".repeat(64)))
///     .parse()?;
/// let relay = efema::Relay::new("https://sync.example.com/efema/", key.clone())?;
/// assert_eq!(relay.to_string(), "https://sync.example.com/efema");
/// assert!(efema::Relay::new("http://sync.example.com", key.clone()).is_err());
/// assert!(efema::Relay::new("http://127.0.0.1:2451", key).is_ok());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct Relay {
    base: String,
    http: Http,
    /// `Bearer <key>`, marked sensitive so no HTTP layer prints it.
    authorization: HeaderValue,
}

/// Why a text is not the address of a relay or a bucket.
#[derive(Debug, thiserror::Error)]
#[error("`{url}` is not {what}: {reason}")]
pub struct InvalidUrl {
    url: String,
    what: &'static str,
    reason: String,
}

impl InvalidUrl {
    pub(crate) fn new(url: &str, what: &'static str, reason: &str) -> Self {
        Self { url: url.to_string(), what, reason: reason.to_string() }
    }
}

/// `url` checked as an address a request with a credential on it may go to:
/// `https://`, or `http://` to this machine, with a host and no query or
/// fragment. `what` names it in the error.
pub(crate) fn address(url: &str, what: &'static str) -> Result<Url, InvalidUrl> {
    let invalid = |reason: &str| InvalidUrl::new(url, what, reason);
    let parsed = Url::parse(url).map_err(|e| invalid(&e.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(invalid("the scheme must be http or https"));
    }
    if parsed.host().is_none() {
        return Err(invalid("there is no host"));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(invalid("the address has no query and no fragment"));
    }
    if parsed.scheme() == "http" && !on_this_machine(&parsed) {
        return Err(invalid(
            "plain http goes only to this machine (localhost, 127.0.0.1, ::1): to another, the credentials would cross the network in the clear - use https",
        ));
    }
    Ok(parsed)
}

impl Relay {
    /// The relay at `url`, reached with `key`: `https://`, or `http://` to
    /// this machine (`localhost`, `127.0.0.1`, `::1`), and a path if the relay
    /// is served under one.
    ///
    /// # Errors
    ///
    /// [`InvalidUrl`] when `url` is not an HTTP address, or is plain HTTP to
    /// another machine.
    pub fn new(url: &str, key: AccessKey) -> Result<Self, InvalidUrl> {
        const WHAT: &str = "a relay address";
        let parsed = address(url, WHAT)?;
        let http = Http::new(|client| client).map_err(|e| InvalidUrl::new(url, WHAT, &e.to_string()))?;
        let mut authorization =
            HeaderValue::from_str(&format!("Bearer {}", key.expose())).expect("an access key is printable ASCII");
        authorization.set_sensitive(true);
        Ok(Self { base: parsed.as_str().trim_end_matches('/').to_string(), http, authorization })
    }

    /// A request with the key on it.
    fn authorized(&self, request: RequestBuilder) -> RequestBuilder {
        request.header(AUTHORIZATION, self.authorization.clone())
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn entries(&self, stream: &StreamName) -> String {
        self.url(&format!("{}/streams/{stream}/entries", efema_proto::API_PREFIX))
    }

    fn unreachable(&self, source: reqwest::Error) -> TransportError {
        TransportError::Unreachable { at: self.base.clone(), source: Box::new(source.without_url()) }
    }

    /// Sends `request` with the key on it - and `body`, if it has one - and
    /// reads the answer whole, giving up once nothing has moved for
    /// [`STALL`]. Once the request is handed over, the answer has
    /// `answer_within` to begin.
    async fn exchange<T: for<'b> minicbor::Decode<'b, ()>>(
        &self,
        request: RequestBuilder,
        body: Option<Vec<u8>>,
        answer_within: Duration,
    ) -> Result<T, TransportError> {
        let request = self.authorized(request);
        let (request, pulse) = match body {
            Some(body) => {
                let pulse = self.http.pulse(STALL);
                let upload = Upload::new(body, pulse.clone(), answer_within);
                let request = request
                    .header(CONTENT_TYPE, HeaderValue::from_static(MEDIA_TYPE))
                    .body(reqwest::Body::wrap(upload));
                (request, pulse)
            }
            None => (request, self.http.pulse(answer_within)),
        };
        let talk = async {
            let mut response = request.send().await.map_err(|e| self.unreachable(e))?;
            pulse.beat(STALL);
            let status = response.status();
            if !is_protocol(response.headers()) {
                return Err(TransportError::NotProtocol {
                    at: self.base.clone(),
                    reason: format!("a {status} answer that is not {MEDIA_TYPE}"),
                });
            }
            let mut body = Vec::new();
            while let Some(piece) = response.chunk().await.map_err(|e| self.unreachable(e))? {
                pulse.beat(STALL);
                body.extend_from_slice(&piece);
            }
            Ok((status, body))
        };
        let (status, body) = tokio::select! {
            answer = talk => answer?,
            quiet = pulse.silence() => return Err(TransportError::Stalled { at: self.base.clone(), quiet }),
        };
        self.decode(status, &body)
    }

    fn decode<T: for<'b> minicbor::Decode<'b, ()>>(
        &self,
        status: StatusCode,
        body: &[u8],
    ) -> Result<T, TransportError> {
        let not_protocol =
            |e: wire::WireError| TransportError::NotProtocol { at: self.base.clone(), reason: e.to_string() };
        if status.is_success() {
            wire::decode(body).map_err(not_protocol)
        } else {
            let problem: Problem = wire::decode(body).map_err(not_protocol)?;
            Err(TransportError::Refused { at: self.base.clone(), problem: Box::new(problem) })
        }
    }
}

/// Whether an answer says it is in the protocol.
fn is_protocol(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case(MEDIA_TYPE))
}

impl fmt::Display for Relay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.base)
    }
}

impl fmt::Debug for Relay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Relay({})", self.base)
    }
}

impl Transport for Relay {
    fn describe(&self) -> String {
        self.base.clone()
    }

    async fn limits(&self) -> Result<Limits, TransportError> {
        let request = self.http.request(Method::GET, self.url(&format!("{}/limits", efema_proto::API_PREFIX)));
        self.exchange(request, None, STALL).await
    }

    async fn append(&self, stream: &StreamName, batch: &Batch) -> Result<Written, TransportError> {
        let request = self.http.request(Method::POST, self.entries(stream));
        self.exchange(request, Some(wire::encode(batch)), STALL).await
    }

    async fn read(&self, stream: &StreamName, after: Option<&Cursor>, limit: usize) -> Result<Page, TransportError> {
        // Cursors, numbers and names are all URL-safe as they are spelled.
        let mut url = format!("{}?limit={limit}", self.entries(stream));
        if let Some(cursor) = after {
            url.push_str(&format!("&after={cursor}"));
        }
        self.exchange(self.http.request(Method::GET, url), None, STALL).await
    }

    async fn wait(&self, watches: &[Watch], timeout: Duration) -> Result<Heads, TransportError> {
        let mut url = self.url(&format!("{}/wait?timeout={}", efema_proto::API_PREFIX, timeout.as_secs()));
        for watch in watches {
            url.push_str(&format!("&watch={watch}"));
        }
        // The relay holds the answer until the stream moves or the time runs
        // out: silence that long is the request working, not a stall.
        self.exchange(self.http.request(Method::GET, url), None, timeout + STALL).await
    }
}

/// Whether `url` leads to this machine: the only place plain HTTP may carry
/// a key.
fn on_this_machine(url: &Url) -> bool {
    // An IPv6 host comes in brackets.
    let Some(host) = url.host_str().map(|host| host.trim_start_matches('[').trim_end_matches(']')) else {
        return false;
    };
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    use lacodda_tear::Tear;

    use super::*;
    use crate::sleep::Clock;

    fn key() -> AccessKey {
        format!("efema_{}", "0".repeat(64)).parse().unwrap()
    }

    /// A real relay, reached through a proxy that can hold its bytes, from a
    /// device whose clock is `clock`. The directory is the relay's. Not on a
    /// phone: a relay locks its directory, which the oldest Android efema
    /// runs on has no call for - and what is Android's own in a sleep, its
    /// clocks, `sleep.rs` reads there.
    async fn asleep_on(clock: Clock) -> (Relay, Tear, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = efema_server::store::Store::open(dir.path()).unwrap();
        let key = store.add_key(&"test".parse().unwrap(), efema_server::Access::Write, "").unwrap();
        let relay = efema_server::Relay::open(dir.path(), efema_server::Config::default()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tear = Tear::start(listener.local_addr().unwrap()).await.unwrap();
        tokio::spawn(relay.serve(listener, std::future::pending()));
        let mut client = Relay::new(&format!("http://{}", tear.addr()), key).unwrap();
        client.http = Http::on(clock, |client| client).unwrap();
        (client, tear, dir)
    }

    /// Asks until a request goes over a connection opened before it: one
    /// answered is back among the kept ones a moment after its answer.
    async fn settled(relay: &Relay, tear: &Tear) -> usize {
        for _ in 0..50 {
            let before = tear.connections();
            tokio::time::sleep(Duration::from_millis(50)).await;
            relay.limits().await.unwrap();
            if before > 0 && tear.connections() == before {
                tokio::time::sleep(Duration::from_millis(50)).await;
                return before;
            }
        }
        panic!("no connection is kept: {} for 50 requests", tear.connections());
    }

    #[cfg_attr(target_os = "android", ignore = "no relay runs on a phone")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_connection_from_before_a_sleep_is_not_used_again() {
        static ASLEEP: AtomicU64 = AtomicU64::new(0);
        let clock = Clock::that_slept(|| Duration::from_secs(ASLEEP.load(Ordering::SeqCst)));
        let (relay, tear, _dir) = asleep_on(clock).await;
        let again = relay.clone();
        let awake = settled(&relay, &tear).await;
        again.limits().await.unwrap();
        assert_eq!(tear.connections(), awake, "a connection is not shared while the device is awake");

        ASLEEP.store(20, Ordering::SeqCst);
        relay.limits().await.unwrap();
        assert_eq!(tear.connections(), awake + 1, "the connection the device slept on was used");
        let woken = settled(&relay, &tear).await;
        again.limits().await.unwrap();
        assert_eq!(tear.connections(), woken, "the new one is not kept, or not shared");
    }

    #[cfg_attr(target_os = "android", ignore = "no relay runs on a phone")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_the_device_slept_on_is_given_up_on_as_it_wakes() {
        static ASLEEP: AtomicU64 = AtomicU64::new(0);
        let clock = Clock::that_slept(|| Duration::from_secs(ASLEEP.load(Ordering::SeqCst)));
        let (relay, tear, _dir) = asleep_on(clock).await;
        tear.stall();
        let asked = tokio::spawn({
            let relay = relay.clone();
            async move { relay.limits().await }
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        let woke = Instant::now();
        ASLEEP.store(3_600, Ordering::SeqCst);
        let failed = asked.await.unwrap().unwrap_err();
        assert!(matches!(failed, TransportError::Stalled { .. }), "{failed:?}");
        assert!(woke.elapsed() < STALL / 3, "given up on {:?} after waking", woke.elapsed());

        tear.flow();
        relay.limits().await.expect("the next request goes through");
    }

    #[cfg_attr(target_os = "android", ignore = "no relay runs on a phone")]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_that_waited_out_the_sleep_is_taken() {
        static ASLEEP: AtomicU64 = AtomicU64::new(0);
        let clock = Clock::that_slept(|| Duration::from_secs(ASLEEP.load(Ordering::SeqCst)));
        let (relay, tear, _dir) = asleep_on(clock).await;
        tear.stall();
        let asked = tokio::spawn(async move { relay.limits().await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        ASLEEP.store(3_600, Ordering::SeqCst);
        tear.flow();
        asked.await.unwrap().expect("the answer was there as the device woke");
    }

    #[test]
    fn plain_http_carries_a_key_only_to_this_machine() {
        for url in [
            "https://sync.example.com",
            "https://sync.example.com/efema/",
            "http://localhost:2451",
            "http://LOCALHOST",
            "http://127.0.0.1:2451",
            "http://127.0.0.2",
            "http://[::1]:2451",
        ] {
            assert!(Relay::new(url, key()).is_ok(), "{url}");
        }
        for url in [
            "http://sync.example.com",
            "http://localhost.example.com",
            "http://127.0.0.1.example.com",
            "http://192.0.2.1:2451",
            "http://[2001:db8::1]:2451",
            "http://0.0.0.0:2451",
            "ftp://127.0.0.1",
            "https://sync.example.com/?space=home",
            "sync.example.com",
        ] {
            let refused = Relay::new(url, key()).err().unwrap_or_else(|| panic!("{url} is taken"));
            assert!(!refused.to_string().contains("efema_"), "{refused}");
        }
    }
}
