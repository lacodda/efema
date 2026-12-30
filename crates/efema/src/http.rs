//! The HTTP client every transport sends its requests through: one set of
//! rules for how long reaching the other side may take, who efema says it
//! is, who judges a server's certificate, and which connections are kept for
//! the next request.
//!
//! The device judges certificates. On a desktop and on iOS the system's
//! verifier is asked as it stands; on Android it answers only an app that has
//! introduced itself, and `android` holds what that takes.
//!
//! What is said to this machine stays on it: plain HTTP goes nowhere else, and
//! the credentials are in it. No proxy the environment names is asked to pass
//! it on, and no resolver where `localhost`, or a name under it, is.
//!
//! A connection is kept while the device is awake. One from before a sleep is
//! not used again: the network may have dropped it without a word, and the
//! request sent into it would say nothing until it is given up on.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::{ClientBuilder, Method, RequestBuilder, Url};

use crate::sleep::{Clock, NAP};
use crate::stall::Pulse;

/// How long reaching a relay, a bucket or a share may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Where `localhost` is, on any port: the first is the one most servers that
/// people run for themselves listen on.
const LOOPBACK: [SocketAddr; 2] =
    [SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0)];

/// Whether `host` is `localhost` or a name under it: this machine by
/// definition (RFC 6761, 6.3), and never a question for a resolver.
fn is_localhost(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host.strip_suffix("localhost").is_some_and(|under| under.is_empty() || under.ends_with('.'))
}

/// Whether `url` leads to this machine: the only place plain HTTP may carry
/// credentials.
pub(crate) fn on_this_machine(url: &Url) -> bool {
    // An IPv6 host comes in brackets.
    let Some(host) = url.host_str().map(|host| host.trim_start_matches('[').trim_end_matches(']')) else {
        return false;
    };
    is_localhost(host) || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// A client for requests to `to`, with what every transport shares already
/// set.
fn client(to: &Url) -> ClientBuilder {
    let mut client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(concat!("efema/", env!("CARGO_PKG_VERSION")));
    if on_this_machine(to) {
        client = client.no_proxy();
        if let Some(host) = to.host_str().filter(|host| is_localhost(host)) {
            client = client.resolve_to_addrs(host, &LOOPBACK);
        }
    }
    #[cfg(target_os = "android")]
    let client = client.tls_backend_preconfigured(crate::android::tls());
    client
}

/// What a transport sends its requests through. Clones share the
/// connections.
#[derive(Clone)]
pub(crate) struct Http(Arc<Shared>);

struct Shared {
    /// Where the requests go: every one to this host.
    to: Url,
    /// What the transport asks of its client beyond what all of them do.
    settings: Box<dyn Fn(ClientBuilder) -> ClientBuilder + Send + Sync>,
    clock: Clock,
    kept: Mutex<Kept>,
}

/// A client, with the connections it keeps.
struct Kept {
    client: reqwest::Client,
    /// How long the device had slept when they were begun.
    asleep: Duration,
}

impl Http {
    /// What requests to `to`, and to what is under it, are sent through.
    pub(crate) fn new(
        to: &Url,
        settings: impl Fn(ClientBuilder) -> ClientBuilder + Send + Sync + 'static,
    ) -> reqwest::Result<Self> {
        Self::on(Clock::DEVICE, to, settings)
    }

    pub(crate) fn on(
        clock: Clock,
        to: &Url,
        settings: impl Fn(ClientBuilder) -> ClientBuilder + Send + Sync + 'static,
    ) -> reqwest::Result<Self> {
        let kept = Mutex::new(Kept { client: settings(client(to)).build()?, asleep: clock.asleep() });
        Ok(Self(Arc::new(Shared { to: to.clone(), settings: Box::new(settings), clock, kept })))
    }

    /// A request, on a connection made since the device last woke.
    pub(crate) fn request(&self, method: Method, url: impl reqwest::IntoUrl) -> RequestBuilder {
        self.awake().request(method, url)
    }

    /// A pulse that starts now, allowed `allowed` until its first beat.
    pub(crate) fn pulse(&self, allowed: Duration) -> Pulse {
        Pulse::new(allowed, self.0.clock)
    }

    /// The client, a new one if the device has slept since it was made: the
    /// connections go with the old one, once what is still under way on them
    /// has ended.
    fn awake(&self) -> reqwest::Client {
        let mut kept = self.0.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let asleep = self.0.clock.asleep();
        if asleep.saturating_sub(kept.asleep) >= NAP {
            // Built once with the same settings, so it is built again; were
            // it not, the old one still sends.
            if let Ok(client) = (self.0.settings)(client(&self.0.to)).build() {
                *kept = Kept { client, asleep };
            }
        }
        kept.client.clone()
    }
}
