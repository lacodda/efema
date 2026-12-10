//! The check where no Java stands between the app and the system: an iOS
//! simulator, and Linux.
//!
//! It needs certificates of an authority this machine trusts, which nobody's
//! machine has on its own: `certs.sh <dir>` makes them, and
//! `PHONE_CHECK_CERTIFICATES` names the directory. Trusting `authority.pem`
//! is up to the platform - `SSL_CERT_FILE` on Linux, `simctl keychain booted
//! add-root-cert` on a simulator. Without the variable the test says it was
//! skipped and passes; `PHONE_CHECK_REQUIRED` makes that a failure.

use std::path::PathBuf;

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_syncs_over_https_with_who_the_device_trusts_and_nobody_else() {
    let Some(certificates) = std::env::var_os("PHONE_CHECK_CERTIFICATES").map(PathBuf::from) else {
        assert!(std::env::var_os("PHONE_CHECK_REQUIRED").is_none(), "PHONE_CHECK_CERTIFICATES is not set");
        eprintln!("skipped: PHONE_CHECK_CERTIFICATES is not set");
        return;
    };
    let (relay, devices) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let served = phone_check::Served::start(relay.path(), &certificates).await.unwrap();
    phone_check::check(&served, devices.path()).await.unwrap();
}
