//! What efema does on a phone, checked on one.
//!
//! The library's own tests run on an Android emulator and an iOS simulator
//! as they are: programs on a real socket, with a relay beside them. What
//! they cannot show is what only an app has - on Android, the Java side that
//! decides whether a server is trusted, and storage of its own. This is that
//! app, reduced to its check: a relay behind HTTPS, with certificates of an
//! authority installed on the device, of one that is not, and for another
//! name.
//!
//! On Android the app in `android/` runs [`check`]; on iOS and Linux, where
//! the system is asked without Java, `tests/https.rs` does.

#[cfg(target_os = "android")]
mod android;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use efema::{AccessKey, Client, Epoch, Error, Relay, Secret, State, StreamName};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::{ServerConfig, crypto};

const PASSPHRASE: &[u8] = b"correct horse battery staple";

/// A relay in this process, and the addresses it is served at over HTTPS,
/// one to a certificate.
pub struct Served {
    key: AccessKey,
    /// Behind a certificate of the authority installed on the device.
    trusted: SocketAddr,
    /// Behind one of an authority the device has never heard of.
    unknown: SocketAddr,
    /// Behind one of the installed authority, for another name.
    misnamed: SocketAddr,
}

impl Served {
    /// Starts the relay on data in `dir`, with the certificates `certs.sh`
    /// left in `certificates`.
    pub async fn start(dir: &Path, certificates: &Path) -> Result<Self> {
        let key = efema_server::store::Store::open(dir)?.add_key(&"phone".parse()?, efema_server::Access::Write, "")?;
        let relay = efema_server::Relay::open(dir, efema_server::Config::default())?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let upstream = listener.local_addr()?;
        tokio::spawn(relay.serve(listener, std::future::pending()));
        Ok(Self {
            key,
            trusted: terminate(certificates, "trusted", upstream).await?,
            unknown: terminate(certificates, "unknown", upstream).await?,
            misnamed: terminate(certificates, "misnamed", upstream).await?,
        })
    }

    fn at(&self, door: SocketAddr) -> Result<Relay> {
        Ok(Relay::new(&format!("https://localhost:{}", door.port()), self.key.clone())?)
    }
}

/// Serves `upstream` over HTTPS with the certificate `name`, as a reverse
/// proxy in front of a relay does.
async fn terminate(certificates: &Path, name: &str, upstream: SocketAddr) -> Result<SocketAddr> {
    let chain = CertificateDer::pem_file_iter(certificates.join(format!("{name}.pem")))
        .with_context(|| format!("no certificate `{name}` in {}", certificates.display()))?
        .collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(certificates.join(format!("{name}.key")))?;
    let config = ServerConfig::builder_with_provider(Arc::new(crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain, key)?;
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let door = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                // A client that does not trust the certificate hangs up here.
                let mut client = acceptor.accept(client).await?;
                let mut relay = TcpStream::connect(upstream).await?;
                tokio::io::copy_bidirectional(&mut client, &mut relay).await
            });
        }
    });
    Ok(door)
}

/// `error` and everything behind it, in one line.
fn whole(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        text = format!("{text}: {error}");
        source = error.source();
    }
    text
}

/// Opens a stream through `relay`, which the device must refuse to talk to,
/// and says why it did.
async fn refused(relay: Relay, state: &State) -> Result<String> {
    let stream: StreamName = "refused".parse()?;
    match Client::open(relay, state, stream, Epoch(1), Secret::Passphrase(PASSPHRASE)).await {
        Ok(_) => bail!("a server the device does not trust was talked to"),
        Err(e @ Error::Transport(_)) => Ok(whole(&e)),
        Err(e) => bail!("refused for another reason: {}", whole(&e)),
    }
}

/// The whole check, with the devices' states in `dir`.
pub async fn check(served: &Served, dir: &Path) -> Result<()> {
    let laptop = State::open(dir.join("laptop.sqlite3"))?;
    let phone = State::open(dir.join("phone.sqlite3"))?;
    let stream: StreamName = "notes".parse()?;
    let secret = Secret::Passphrase(PASSPHRASE);

    // Through a certificate the device trusts: there, back, and a wait that
    // the relay wakes.
    let on_laptop = Client::open(served.at(served.trusted)?, &laptop, stream.clone(), Epoch(1), secret).await?;
    let secret = Secret::Passphrase(PASSPHRASE);
    let on_phone = Client::open(served.at(served.trusted)?, &phone, stream.clone(), Epoch(1), secret).await?;
    let pulled = on_phone.pull().await?;
    on_phone.ack(&pulled).await?;
    let (woken, sent) = tokio::join!(on_phone.wait(Duration::from_secs(20)), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        on_laptop.push([b"over https".as_slice(), b"and back"]).await
    });
    sent?;
    ensure!(woken?, "a wait slept through a push");
    let pulled = on_phone.pull().await?;
    let items: Vec<&[u8]> = pulled.entries.iter().map(|entry| entry.data.as_slice()).collect();
    ensure!(items == [b"over https".as_slice(), b"and back"], "the phone read something else");
    on_phone.ack(&pulled).await?;

    // Through ones it does not.
    let why = refused(served.at(served.unknown)?, &phone).await?;
    ensure!(why.contains("UnknownIssuer"), "an unknown authority was refused as: {why}");
    let why = refused(served.at(served.misnamed)?, &phone).await?;
    // In the words of one platform or another.
    let misnamed = ["not valid for name", "NotValidForName"].iter().any(|words| why.contains(words));
    ensure!(misnamed, "a certificate for another name was refused as: {why}");

    // A phone offline: thousands of items wait in the state, and letting go
    // of them is one statement that changes most of the file. SQLite keeps
    // what such a statement may have to undo, and an app on Android has no
    // /tmp to keep it in.
    drop(on_phone);
    let gone = TcpListener::bind("127.0.0.1:0").await?.local_addr()?;
    let offline = Relay::new(&format!("http://{gone}"), served.key.clone())?;
    let secret = Secret::Passphrase(PASSPHRASE);
    let on_phone = Client::open(offline, &phone, stream.clone(), Epoch(1), secret).await?;
    for round in 0..40u32 {
        let items: Vec<Vec<u8>> = (0..500u32).map(|item| [round.to_le_bytes(), item.to_le_bytes()].concat()).collect();
        match on_phone.push(&items).await {
            Err(Error::Unsent { .. }) => {}
            other => bail!("a push with no relay to take it: {other:?}"),
        }
    }
    let queue = on_phone.queue().await?;
    ensure!(queue.items == 40 * 500, "{} items wait", queue.items);
    drop(on_phone);
    phone.forget(&stream)?;
    Ok(())
}
