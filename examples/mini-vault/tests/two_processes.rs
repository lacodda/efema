//! Two devices as two processes: the built `mini-vault` binary, run once per
//! step against a real relay, each with a folder and a state of its own.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;
use tokio::sync::oneshot;

const PASSPHRASE: &str = "a passphrase for tests only";

struct Relay {
    url: String,
    key: String,
    _stop: oneshot::Sender<()>,
    _dir: TempDir,
}

async fn relay() -> Relay {
    let dir = tempfile::tempdir().unwrap();
    let store = efema_server::store::Store::open(dir.path()).unwrap();
    let key = store.add_key(&"vaults".parse().unwrap(), efema_server::Access::Write, "").unwrap().expose();
    drop(store);
    let relay = efema_server::Relay::open(dir.path(), efema_server::Config::default()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(relay.serve(listener, async move {
        let _ = stopped.await;
    }));
    Relay { url, key, _stop: stop, _dir: dir }
}

struct Device {
    root: TempDir,
}

impl Device {
    fn new() -> Self {
        Self { root: tempfile::tempdir().unwrap() }
    }

    fn folder(&self) -> PathBuf {
        self.root.path().join("folder")
    }

    fn run(&self, relay: &Relay, args: &[&str]) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_mini-vault"))
            .args(["--relay", &relay.url, "--folder"])
            .arg(self.folder())
            .arg("--state")
            .arg(self.root.path().join("state"))
            .args(args)
            .env("MINI_VAULT_PASSPHRASE", PASSPHRASE)
            .env("MINI_VAULT_KEY", &relay.key)
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "mini-vault {args:?} failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
    }

    /// The app as it is run on a device that was told nothing but `env`: no
    /// address and no key.
    fn alone(&self, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_mini-vault"))
            .arg("--folder")
            .arg(self.folder())
            .arg("--state")
            .arg(self.root.path().join("state"))
            .args(args)
            .env("MINI_VAULT_PASSPHRASE", PASSPHRASE)
            .envs(env.iter().copied())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }

    /// One sync, as a process of its own.
    fn sync(&self, relay: &Relay) -> String {
        self.run(relay, &["sync", "--once"])
    }

    fn write(&self, path: &str, content: &[u8]) {
        let path = self.folder().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn remove(&self, path: &str) {
        std::fs::remove_file(self.folder().join(path)).unwrap();
    }

    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, dir: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, found);
                } else {
                    let relative = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                    found.insert(relative, std::fs::read(&path).unwrap());
                }
            }
        }
        let mut found = BTreeMap::new();
        walk(&self.folder(), &self.folder(), &mut found);
        found
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_processes_keep_two_folders_the_same() {
    let relay = relay().await;
    let (laptop, desktop) = (Device::new(), Device::new());

    // A folder with some shape to it: nested, binary, empty, unicode names.
    laptop.write("notes/plan.md", b"# Plan\n\n- ship 0.2\n");
    laptop.write("notes/2026/october.md", b"busy");
    laptop.write("photo.bin", &(0..=255u8).cycle().take(70_000).collect::<Vec<_>>());
    laptop.write("empty.txt", b"");
    laptop.write("заметки/идея.md", "не забыть".as_bytes());
    laptop.sync(&relay);
    desktop.sync(&relay);
    assert_eq!(desktop.files(), laptop.files());

    // An edit and a removal travel the other way.
    desktop.write("notes/plan.md", b"# Plan\n\n- ship 0.2\n- then 0.3\n");
    desktop.remove("empty.txt");
    desktop.sync(&relay);
    laptop.sync(&relay);
    assert_eq!(laptop.files(), desktop.files());
    assert!(!laptop.files().contains_key("empty.txt"));

    // Both edit one file before hearing from the other: both versions
    // survive, on both devices, under the same names.
    laptop.write("notes/2026/october.md", b"busy - laptop");
    desktop.write("notes/2026/october.md", b"busy - desktop");
    laptop.sync(&relay);
    let said = desktop.sync(&relay);
    assert!(said.contains("conflict: both versions kept"), "{said}");
    laptop.sync(&relay);
    desktop.sync(&relay);
    let files = laptop.files();
    assert_eq!(files, desktop.files());
    let october: Vec<&Vec<u8>> =
        files.iter().filter(|(path, _)| path.starts_with("notes/2026/october")).map(|(_, c)| c).collect();
    assert_eq!(october.len(), 2, "{:?}", files.keys());
    assert!(october.contains(&&b"busy - laptop".to_vec()) && october.contains(&&b"busy - desktop".to_vec()));

    // Settled: another round sends nothing.
    assert_eq!(laptop.sync(&relay), "");
    assert_eq!(desktop.sync(&relay), "");

    let report = desktop.run(&relay, &["doctor"]);
    assert!(report.contains("up to date"), "{report}");
}

/// A key in plain HTTP is for this machine alone: a proxy the environment
/// names is not handed it, under whichever name the machine is called -
/// `efema.localhost` is this machine too, and no resolver is asked for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_for_this_machine_is_not_handed_to_a_proxy() {
    let relay = relay().await;
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let named = format!("http://{}", proxy.local_addr().unwrap());
    let env =
        [("HTTP_PROXY", named.as_str()), ("http_proxy", &named), ("ALL_PROXY", &named), ("MINI_VAULT_KEY", &relay.key)];
    let port = relay.url.rsplit_once(':').unwrap().1;
    for host in ["127.0.0.1", "localhost", "efema.localhost"] {
        let device = Device::new();
        device.write("notes/plan.md", b"for this machine");
        let url = format!("http://{host}:{port}");
        let output = device.alone(&["--relay", &url, "--stream", "named", "sync", "--once"], &env);
        assert!(output.status.success(), "{url}: {}", String::from_utf8_lossy(&output.stderr));
    }
    let asked = proxy.accept().map(|(_, from)| from);
    assert!(asked.is_err(), "the proxy was asked, from {asked:?}");
}

/// The folder's stream moved to another relay with `mini-vault copy`: each
/// device syncs there with the state it has, and reads nothing twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_moved_to_another_relay_syncs_on_from_where_it_was() {
    let (old, new) = (relay().await, relay().await);
    let (laptop, desktop) = (Device::new(), Device::new());
    laptop.write("plan.md", b"before the move");
    laptop.sync(&old);
    desktop.sync(&old);

    let output = Command::new(env!("CARGO_BIN_EXE_mini-vault"))
        .args(["--relay", &old.url, "copy", "--to-relay", &new.url])
        .env("MINI_VAULT_KEY", &old.key)
        .env("MINI_VAULT_TO_KEY", &new.key)
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "copy failed:\n{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    assert!(stdout.starts_with("copied 2 batch(es), 2 entries: vault is the same at "), "{stdout}");

    // Nothing to apply on either side: each reads on from its cursor.
    assert_eq!(desktop.sync(&new), "");
    laptop.write("plan.md", b"after the move");
    laptop.sync(&new);
    assert!(desktop.sync(&new).contains("applied 1 change(s)"));
    assert_eq!(desktop.files(), laptop.files());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_joins_with_an_invitation_and_the_passphrase() {
    let relay = relay().await;
    let laptop = Device::new();
    laptop.write("notes/plan.md", b"the plan");
    laptop.run(&relay, &["--stream", "home", "sync", "--once"]);
    let line = laptop.run(&relay, &["--stream", "home", "invite"]);
    assert_eq!(line.lines().count(), 1, "the invitation and nothing else: {line}");
    assert!(!line.contains(&relay.key) && !line.contains(PASSPHRASE), "{line}");

    // Nothing is known on the new device, and nothing of it is kept while
    // the invitation does not let it in.
    let phone = Device::new();
    let lost = phone.alone(&["sync", "--once"], &[]);
    assert!(String::from_utf8_lossy(&lost.stderr).contains("`join` with an invitation"), "{lost:?}");
    let cut = &line.trim()[..60];
    for (invite, passphrase, said) in [
        (cut, PASSPHRASE, "cut short"),
        ("https://sync.example.com", PASSPHRASE, "not an efema invitation"),
        (line.trim(), "another passphrase", "passphrase"),
    ] {
        let env = [("MINI_VAULT_INVITE", invite), ("MINI_VAULT_PASSPHRASE", passphrase)];
        let refused = phone.alone(&["join"], &env);
        assert!(!refused.status.success(), "{refused:?}");
        let error = String::from_utf8_lossy(&refused.stderr);
        assert!(error.contains(said) && !error.contains(cut), "{error}");
        assert!(!phone.alone(&["sync", "--once"], &[]).status.success(), "joined with {invite}");
    }

    let joined = phone.alone(&["join"], &[("MINI_VAULT_INVITE", &line)]);
    let said = String::from_utf8_lossy(&joined.stdout);
    assert!(joined.status.success(), "{joined:?}");
    assert!(said.contains(&format!("joined home at {}", relay.url)), "{said}");

    // From here on it needs neither the address nor the key - and goes both
    // ways, on the stream it was invited to.
    let synced = phone.alone(&["sync", "--once"], &[]);
    assert!(synced.status.success(), "{synced:?}");
    assert_eq!(phone.files(), laptop.files());
    phone.write("notes/from the phone.md", b"back");
    assert!(phone.alone(&["sync", "--once"], &[]).status.success());
    laptop.run(&relay, &["--stream", "home", "sync", "--once"]);
    assert_eq!(phone.files(), laptop.files());

    // And invites the next one with what it has.
    let again = phone.alone(&["invite"], &[]);
    assert_eq!(String::from_utf8(again.stdout).unwrap(), line);
}
