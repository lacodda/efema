//! The HTTP client every transport sends its requests through: one set of
//! rules for how long reaching the other side may take, who efema says it
//! is, and who judges a server's certificate.
//!
//! The device does. On a desktop and on iOS the system's verifier is asked
//! as it stands; on Android it answers only an app that has introduced
//! itself, and `android` holds what that takes.

use std::time::Duration;

/// How long reaching a relay, a bucket or a share may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// A client with what every transport shares already set.
pub(crate) fn client() -> reqwest::ClientBuilder {
    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(concat!("efema/", env!("CARGO_PKG_VERSION")));
    #[cfg(target_os = "android")]
    let client = client.tls_backend_preconfigured(crate::android::tls());
    client
}
