//! `mini-vault`: keep a folder in sync with other devices through an efema
//! relay, an S3 bucket or a WebDAV share.
//!
//! ```console
//! $ export MINI_VAULT_KEY="$(efema-server keys add notes write)"
//! $ export MINI_VAULT_PASSPHRASE='a long passphrase, not this one'
//! $ mini-vault --relay http://127.0.0.1:2451 --folder ./notes --state ./notes-state sync
//! $ mini-vault --relay http://127.0.0.1:2451 --folder ./notes --state ./notes-state doctor
//! ```
//!
//! Through a bucket, the credentials come from `AWS_ACCESS_KEY_ID` and
//! `AWS_SECRET_ACCESS_KEY` - with `AWS_SESSION_TOKEN`, when they are
//! temporary ones - and the region from `AWS_REGION` or `--region`:
//!
//! ```console
//! $ mini-vault --bucket https://notes.s3.eu-central-1.amazonaws.com --region eu-central-1 --folder ./notes --state ./notes-state sync
//! ```
//!
//! Through a WebDAV share, the folder's address with `--dav`, the user with
//! `--dav-user` and the password from `MINI_VAULT_DAV_PASSWORD`:
//!
//! ```console
//! $ export MINI_VAULT_DAV_PASSWORD='an app password'
//! $ mini-vault --dav https://cloud.example.com/remote.php/dav/files/me/sync --dav-user me --folder ./notes --state ./notes-state sync
//! ```
//!
//! Another device joins with an invitation: the place, the key and the
//! stream's name as one line, made where the folder syncs already. The
//! passphrase is not in it:
//!
//! ```console
//! $ mini-vault --relay http://127.0.0.1:2451 invite > invitation.txt
//! $ mini-vault --state ./phone-state join < invitation.txt
//! $ mini-vault --folder ./phone --state ./phone-state sync
//! ```
//!
//! Moving the folder's stream from a relay to a bucket - each device then
//! syncs through the bucket with the state it has:
//!
//! ```console
//! $ mini-vault --relay http://127.0.0.1:2451 copy --to-bucket https://notes.s3.eu-central-1.amazonaws.com --to-region eu-central-1
//! ```

use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use efema::{
    AccessKey, Bucket, Client, Credentials, Epoch, Invite, Place, Relay, Secret, State, StreamName, Transport, WebDav,
    copy,
};
use mini_vault::{Summary, Vault};

/// Keep a folder in sync with other devices through an efema relay, an S3
/// bucket or a WebDAV share.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The relay.
    #[arg(long, env = "MINI_VAULT_RELAY")]
    relay: Option<String>,
    /// The access key the relay's operator handed out for this folder's
    /// space.
    #[arg(long, env = "MINI_VAULT_KEY", hide_env_values = true)]
    key: Option<AccessKey>,
    /// An S3 bucket to sync through instead of a relay: its address. The
    /// credentials come from AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY,
    /// and AWS_SESSION_TOKEN when they are temporary.
    #[arg(long, env = "MINI_VAULT_BUCKET")]
    bucket: Option<String>,
    /// The bucket's region.
    #[arg(long, env = "AWS_REGION")]
    region: Option<String>,
    /// The prefix in the bucket the stream is under, if not at its root.
    #[arg(long, env = "MINI_VAULT_PREFIX")]
    prefix: Option<String>,
    /// A WebDAV share to sync through instead of a relay: the address of
    /// its folder.
    #[arg(long, env = "MINI_VAULT_DAV")]
    dav: Option<String>,
    /// The user to log in to the share as.
    #[arg(long, env = "MINI_VAULT_DAV_USER")]
    dav_user: Option<String>,
    /// The password - an app password, where the share hands those out - to
    /// log in to the share with.
    #[arg(long, env = "MINI_VAULT_DAV_PASSWORD", hide_env_values = true)]
    dav_password: Option<String>,
    /// The stream the folder syncs through: `vault`, or the one this device
    /// was invited to.
    #[arg(long)]
    stream: Option<StreamName>,
    /// The folder to keep in sync - for `sync`.
    #[arg(long)]
    folder: Option<PathBuf>,
    /// Where this device keeps its sync state, outside the folder - for
    /// `sync`, `doctor` and `join`.
    #[arg(long)]
    state: Option<PathBuf>,
    /// The stream's passphrase - for `sync`, `doctor` and `join`.
    #[arg(long, env = "MINI_VAULT_PASSPHRASE", hide_env_values = true)]
    passphrase: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Sync now, then on every change until stopped.
    Sync {
        /// Sync once and exit.
        #[arg(long)]
        once: bool,
    },
    /// Report on this device's sync.
    Doctor,
    /// Print an invitation for another device: the place, the key and the
    /// stream's name as one line. It lets whoever has it in, so hand it over
    /// as you would the key; the passphrase is not in it.
    Invite,
    /// Join the stream an invitation leads to. The invitation is read from
    /// MINI_VAULT_INVITE or standard input - not from the command line, which
    /// every process of the machine can read - and kept in this device's
    /// state directory: `sync` and `doctor` need no address after that.
    Join,
    /// Copy the stream to another relay, bucket or share, every batch at the
    /// position it has: each device then syncs through the copy with the
    /// state it has. Run again, it brings over what was written since.
    Copy {
        /// The relay to copy to.
        #[arg(long, env = "MINI_VAULT_TO_RELAY")]
        to_relay: Option<String>,
        /// The access key to the space there.
        #[arg(long, env = "MINI_VAULT_TO_KEY", hide_env_values = true)]
        to_key: Option<AccessKey>,
        /// The bucket to copy to, reached with AWS_ACCESS_KEY_ID and
        /// AWS_SECRET_ACCESS_KEY, and AWS_SESSION_TOKEN when they are
        /// temporary.
        #[arg(long, env = "MINI_VAULT_TO_BUCKET")]
        to_bucket: Option<String>,
        /// Its region, if not the one --region gives.
        #[arg(long)]
        to_region: Option<String>,
        /// The prefix in it.
        #[arg(long)]
        to_prefix: Option<String>,
        /// The WebDAV share to copy to: the address of its folder.
        #[arg(long, env = "MINI_VAULT_TO_DAV")]
        to_dav: Option<String>,
        /// The user to log in to it as, if not the one --dav-user gives.
        #[arg(long, env = "MINI_VAULT_TO_DAV_USER")]
        to_dav_user: Option<String>,
        /// The password to log in to it with, if not the one
        /// MINI_VAULT_DAV_PASSWORD gives.
        #[arg(long, env = "MINI_VAULT_TO_DAV_PASSWORD", hide_env_values = true)]
        to_dav_password: Option<String>,
    },
}

/// Where a stream is: a relay, a bucket, or a share.
enum Remote {
    Relay(Relay),
    Bucket(Bucket),
    Dav(WebDav),
}

/// What the command line says of where a stream is.
#[derive(Clone)]
struct Where {
    relay: Option<String>,
    key: Option<AccessKey>,
    bucket: Option<String>,
    region: Option<String>,
    prefix: Option<String>,
    dav: Option<String>,
    dav_user: Option<String>,
    dav_password: Option<String>,
}

impl Remote {
    fn new(at: Where) -> Result<Self> {
        match (at.relay, at.bucket, at.dav) {
            (Some(url), None, None) => {
                let key = at.key.context("a relay needs an access key: MINI_VAULT_KEY or --key")?;
                Ok(Self::Relay(Relay::new(&url, key)?))
            }
            (None, Some(url), None) => {
                let region = at.region.context("a bucket needs its region: AWS_REGION or --region")?;
                let bucket = Bucket::new(&url, &region, mini_vault::credentials_from_env()?)?;
                Ok(Self::Bucket(match at.prefix {
                    Some(prefix) => bucket.within(&prefix)?,
                    None => bucket,
                }))
            }
            (None, None, Some(url)) => {
                let user = at.dav_user.context("a share needs a user: MINI_VAULT_DAV_USER or --dav-user")?;
                let password =
                    at.dav_password.context("a share needs a password: MINI_VAULT_DAV_PASSWORD or --dav-password")?;
                Ok(Self::Dav(WebDav::new(&url, &user, &password)?))
            }
            (None, None, None) => bail!("nowhere to reach the stream: a relay, a bucket or a share"),
            _ => bail!("a relay, a bucket or a share - one of them"),
        }
    }
}

/// The place on the command line or in the environment, if one is named.
fn named(cli: &Cli) -> Option<Where> {
    (cli.relay.is_some() || cli.bucket.is_some() || cli.dav.is_some()).then(|| Where {
        relay: cli.relay.clone(),
        key: cli.key.clone(),
        bucket: cli.bucket.clone(),
        region: cli.region.clone(),
        prefix: cli.prefix.clone(),
        dav: cli.dav.clone(),
        dav_user: cli.dav_user.clone(),
        dav_password: cli.dav_password.clone(),
    })
}

/// The stream a folder syncs through when nothing names another.
fn default_stream() -> StreamName {
    "vault".parse().expect("`vault` is a stream's name")
}

/// The invitation another device joins this folder's stream with.
fn invitation(at: Where, stream: StreamName) -> Result<Invite> {
    // Made for this device's own sake first: an address or a key it could not
    // use itself is not worth handing on.
    let Where { relay, key, bucket, region, prefix, dav, dav_user, dav_password } = at.clone();
    drop(Remote::new(at)?);
    if let (Some(url), Some(key)) = (relay, key) {
        return Ok(Invite::to_relay(stream, url, key));
    }
    if let (Some(url), Some(region)) = (bucket, region) {
        if std::env::var_os("AWS_SESSION_TOKEN").is_some() {
            bail!("these credentials are temporary, and would run out on the other device: invite with lasting ones");
        }
        let (id, secret) = (std::env::var("AWS_ACCESS_KEY_ID")?, std::env::var("AWS_SECRET_ACCESS_KEY")?);
        return Ok(Invite::to_bucket(stream, url, region, prefix, id, secret));
    }
    let (Some(url), Some(user), Some(password)) = (dav, dav_user, dav_password) else {
        unreachable!("a place that opened has all it needs");
    };
    Ok(Invite::to_share(stream, url, user, password))
}

impl Remote {
    fn invited(place: &Place) -> Result<Self> {
        Ok(match place {
            Place::Relay { url, key, .. } => Self::Relay(Relay::new(url, key.clone())?),
            Place::Bucket { url, region, prefix, id, secret, .. } => {
                let bucket = Bucket::new(url, region, Credentials::new(id, secret))?;
                Self::Bucket(match prefix {
                    Some(prefix) => bucket.within(prefix)?,
                    None => bucket,
                })
            }
            Place::WebDav { url, user, password, .. } => Self::Dav(WebDav::new(url, user, password)?),
            _ => bail!("the invitation leads to a kind of place this mini-vault does not know"),
        })
    }
}

/// Where a device keeps the invitation it joined with.
///
/// In the clear, in a file only its user reads: enough for an example. An app
/// keeps the access where the system keeps secrets.
fn joined(state_dir: &Path) -> PathBuf {
    state_dir.join("invitation")
}

fn read_invitation() -> Result<Invite> {
    let text = match std::env::var("MINI_VAULT_INVITE") {
        Ok(text) => text,
        Err(_) => {
            if std::io::stdin().is_terminal() {
                eprintln!("Paste the invitation, then end the input:");
            }
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text).context("reading the invitation")?;
            text
        }
    };
    ensure!(!text.trim().is_empty(), "no invitation: MINI_VAULT_INVITE and standard input have nothing in them");
    Ok(text.parse()?)
}

fn keep_invitation(path: &Path, invite: &Invite) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    writeln!(options.open(path)?, "{}", invite.expose())
}

/// The format of what this app writes - a [`mini_vault::Change`] in CBOR.
const EPOCH: Epoch = Epoch(1);

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    const PLACES: &str = "--relay (MINI_VAULT_RELAY), --bucket (MINI_VAULT_BUCKET) or --dav (MINI_VAULT_DAV)";
    if let Command::Join = cli.command {
        return join(cli).await;
    }
    // A place that is named wins over the one this device was invited to.
    let kept = cli.state.as_deref().map(joined).filter(|path| path.is_file());
    let (from, stream) = match (named(&cli), kept) {
        (Some(at), _) => {
            let stream = cli.stream.clone().unwrap_or_else(default_stream);
            if let Command::Invite = cli.command {
                println!("{}", invitation(at, stream).context(PLACES)?.expose());
                return Ok(());
            }
            (Remote::new(at).context(PLACES)?, stream)
        }
        (None, Some(path)) => {
            let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            let invite: Invite = text.parse().with_context(|| format!("reading {}", path.display()))?;
            if let Command::Invite = cli.command {
                println!("{}", invite.expose());
                return Ok(());
            }
            (Remote::invited(invite.place())?, cli.stream.clone().unwrap_or_else(|| invite.stream().clone()))
        }
        (None, None) => bail!("nowhere to reach the stream: {PLACES}, or `join` with an invitation"),
    };
    if let Command::Copy { to_relay, to_key, to_bucket, to_region, to_prefix, to_dav, to_dav_user, to_dav_password } =
        &cli.command
    {
        let to = Remote::new(Where {
            relay: to_relay.clone(),
            key: to_key.clone(),
            bucket: to_bucket.clone(),
            region: to_region.clone().or_else(|| cli.region.clone()),
            prefix: to_prefix.clone(),
            dav: to_dav.clone(),
            dav_user: to_dav_user.clone().or_else(|| cli.dav_user.clone()),
            dav_password: to_dav_password.clone().or_else(|| cli.dav_password.clone()),
        })
        .context(
            "--to-relay (MINI_VAULT_TO_RELAY), --to-bucket (MINI_VAULT_TO_BUCKET) or --to-dav (MINI_VAULT_TO_DAV)",
        )?;
        return match from {
            Remote::Relay(from) => copy_to(&from, to, &stream).await,
            Remote::Bucket(from) => copy_to(&from, to, &stream).await,
            Remote::Dav(from) => copy_to(&from, to, &stream).await,
        };
    }
    match from {
        Remote::Relay(relay) => through(relay, stream, cli).await,
        Remote::Bucket(bucket) => through(bucket, stream, cli).await,
        Remote::Dav(share) => through(share, stream, cli).await,
    }
}

/// Opens the stream an invitation leads to, and keeps the invitation once it
/// has let this device in: a wrong passphrase, a revoked key or a relay that
/// is not there is said now, and nothing is kept.
async fn join(cli: Cli) -> Result<()> {
    let state_dir = cli.state.context("--state: where this device keeps its sync state")?;
    let passphrase = cli.passphrase.context("the stream's passphrase: MINI_VAULT_PASSPHRASE or --passphrase")?;
    let invite = read_invitation()?;
    std::fs::create_dir_all(&state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
    let state = State::open(state_dir.join("sync.sqlite3"))?;
    let secret = Secret::Passphrase(passphrase.as_bytes());
    let entries = match Remote::invited(invite.place())? {
        Remote::Relay(relay) => first_look(relay, &state, &invite, secret).await?,
        Remote::Bucket(bucket) => first_look(bucket, &state, &invite, secret).await?,
        Remote::Dav(share) => first_look(share, &state, &invite, secret).await?,
    };
    keep_invitation(&joined(&state_dir), &invite).context("keeping the invitation")?;
    println!("joined {} at {}: {entries}", invite.stream(), invite.place().url());
    Ok(())
}

/// What there is to read in the stream, for a device that meets it - or has
/// synced it before, and is invited again.
async fn first_look<T: Transport>(
    transport: T,
    state: &State,
    invite: &Invite,
    secret: Secret<'_>,
) -> Result<&'static str> {
    let client = Client::open(transport, state, invite.stream().clone(), EPOCH, secret).await?;
    let read_before = client.cursor().await?.seq > 0;
    let to_read = !client.pull().await?.entries.is_empty();
    Ok(match (read_before, to_read) {
        (false, true) => "its files come with the first sync",
        (false, false) => "nothing in it yet",
        (true, true) => "this device has synced it before, and what is new comes with the next sync",
        (true, false) => "this device has all of it already",
    })
}

async fn copy_to<F: Transport>(from: &F, to: Remote, stream: &StreamName) -> Result<()> {
    let copied = match &to {
        Remote::Relay(to) => copy(from, to, stream).await?,
        Remote::Bucket(to) => copy(from, to, stream).await?,
        Remote::Dav(to) => copy(from, to, stream).await?,
    };
    let at = match to {
        Remote::Relay(to) => to.to_string(),
        Remote::Bucket(to) => to.to_string(),
        Remote::Dav(to) => to.to_string(),
    };
    println!(
        "copied {} batch(es), {} entries: {stream} is the same at {at} up to position {}",
        copied.batches, copied.entries, copied.cursor.seq
    );
    Ok(())
}

async fn through<T: Transport>(transport: T, stream: StreamName, cli: Cli) -> Result<()> {
    let state_dir = cli.state.context("--state: where this device keeps its sync state")?;
    let passphrase = cli.passphrase.context("the stream's passphrase: MINI_VAULT_PASSPHRASE or --passphrase")?;
    std::fs::create_dir_all(&state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
    let folder = match &cli.command {
        Command::Sync { .. } => {
            let folder = cli.folder.clone().context("--folder: the folder to keep in sync")?;
            std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
            if inside(&state_dir, &folder)? {
                bail!("the state directory must be outside the folder it syncs");
            }
            Some(folder)
        }
        _ => None,
    };
    let state = State::open(state_dir.join("sync.sqlite3"))?;
    let client = Client::open(transport, &state, stream, EPOCH, Secret::Passphrase(passphrase.as_bytes())).await?;

    match cli.command {
        Command::Doctor => {
            println!("{}", client.doctor().await);
            Ok(())
        }
        Command::Copy { .. } | Command::Invite | Command::Join => unreachable!("answered before a client is opened"),
        Command::Sync { once } => {
            let folder = folder.expect("a sync has its folder");
            let mut vault = Vault::open(client, &folder, &state_dir.join("index"))?;
            // Why the last round failed, said once however many fail for it.
            let mut why = None;
            loop {
                match vault.sync().await {
                    Ok(summary) => {
                        if why.take().is_some() {
                            println!("syncing again");
                        }
                        report(&summary);
                    }
                    Err(e) if once || !goes_on(&e) => return Err(e),
                    // The network comes and goes; what was not sent waits on
                    // this device, and the next round sends it.
                    Err(e) => {
                        let now = Some(format!("{e:#}"));
                        if why != now {
                            eprintln!("sync stopped: {e:#} - trying again");
                            why = now;
                        }
                    }
                }
                if once {
                    return Ok(());
                }
                // Woken at once by a relay when another device writes - by a
                // bucket or a share within a few seconds; the timeout is how
                // often local changes are looked for. After a failure there
                // is a pause whatever the wait says: it returns at once when
                // there is something to read, and what failed may be the
                // reading of it.
                let failed = why.is_some();
                let pause = async {
                    if failed || vault.client().wait(PAUSE).await.is_err() {
                        tokio::time::sleep(PAUSE).await;
                    }
                };
                tokio::select! {
                    () = pause => {}
                    _ = tokio::signal::ctrl_c() => return Ok(()),
                }
            }
        }
    }
}

/// How often local changes are looked for, and how long a sync that failed
/// waits before the next.
const PAUSE: Duration = Duration::from_secs(5);

/// Whether the next round may do what this one did not: the network is back, a
/// file is no longer held by another program. A stream that is gone or a key
/// that was revoked stays so, and the person is told instead. A device that
/// only reads goes on reading.
fn goes_on(e: &anyhow::Error) -> bool {
    match e.downcast_ref::<efema::Error>() {
        Some(e) => e.is_temporary() || matches!(e, efema::Error::ReadOnly { .. }),
        None => true,
    }
}

fn report(summary: &Summary) {
    if summary.applied > 0 || summary.pushed > 0 {
        println!("applied {} change(s), sent {}", summary.applied, summary.pushed);
    }
    for copy in &summary.conflicts {
        println!("conflict: both versions kept, the other one as {copy}");
    }
    for refused in &summary.refused {
        eprintln!("skipped: {refused}");
    }
    for file in &summary.too_large {
        eprintln!("not sent: {file}");
    }
}

fn inside(path: &Path, folder: &Path) -> Result<bool> {
    let path = path.canonicalize()?;
    let folder = folder.canonicalize()?;
    Ok(path.starts_with(folder))
}
