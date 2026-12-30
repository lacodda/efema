//! The HTTP client every transport sends its requests through: one set of
//! rules for how long reaching the other side may take, who efema says it
//! is, who judges a server's certificate, and which connections are kept for
//! the next request.
//!
//! The device judges certificates. On a desktop and on iOS the system's
//! verifier is asked as it stands; on Android it answers only an app that has
//! introduced itself, and `android` holds what that takes.
//!
//! A connection is kept while the device is awake. One from before a sleep is
//! not used again: the network may have dropped it without a word, and the
//! request sent into it would say nothing until it is given up on.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::{ClientBuilder, Method, RequestBuilder};

use crate::sleep::{Clock, NAP};
use crate::stall::Pulse;

/// How long reaching a relay, a bucket or a share may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// A client with what every transport shares already set.
fn client() -> ClientBuilder {
    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(concat!("efema/", env!("CARGO_PKG_VERSION")));
    #[cfg(target_os = "android")]
    let client = client.tls_backend_preconfigured(crate::android::tls());
    client
}

/// What a transport sends its requests through. Clones share the
/// connections.
#[derive(Clone)]
pub(crate) struct Http(Arc<Shared>);

struct Shared {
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
    pub(crate) fn new(
        settings: impl Fn(ClientBuilder) -> ClientBuilder + Send + Sync + 'static,
    ) -> reqwest::Result<Self> {
        Self::on(Clock::DEVICE, settings)
    }

    pub(crate) fn on(
        clock: Clock,
        settings: impl Fn(ClientBuilder) -> ClientBuilder + Send + Sync + 'static,
    ) -> reqwest::Result<Self> {
        let kept = Mutex::new(Kept { client: settings(client()).build()?, asleep: clock.asleep() });
        Ok(Self(Arc::new(Shared { settings: Box::new(settings), clock, kept })))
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
            if let Ok(client) = (self.0.settings)(client()).build() {
                *kept = Kept { client, asleep };
            }
        }
        kept.client.clone()
    }
}
