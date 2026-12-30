//! A stream on a WebDAV share, against a real WebDAV server over a real
//! socket: Apache's `mod_dav`, `rclone serve webdav`, Nextcloud and ownCloud
//! Infinite Scale in CI, any share on a developer's machine.
//!
//! The share comes from the environment - `EFEMA_TEST_DAV` (the folder the
//! tests write under, `http://127.0.0.1:8080/efema-test`),
//! `EFEMA_TEST_DAV_USER` and `EFEMA_TEST_DAV_PASSWORD`, and a login to the
//! same folder that only reads it - `EFEMA_TEST_DAV_READER`, the folder's
//! address for that login, `EFEMA_TEST_DAV_READER_USER` and
//! `EFEMA_TEST_DAV_READER_PASSWORD`, left empty for a server with one login
//! only, which leaves that one test out. Without a share these tests say
//! they are skipped and pass; with `EFEMA_TEST_DAV_REQUIRED` set they fail
//! instead, so the CI job that runs them cannot go green without a share. The move between a share and a bucket also takes the bucket of
//! `tests/bucket.rs` (`EFEMA_TEST_BUCKET` and the rest), and leaves the
//! bucket out without it unless `EFEMA_TEST_BUCKET_REQUIRED` is set. Every
//! test writes streams of its own, under fresh names.

mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Device, NEW_PASSPHRASE, PASSPHRASE, Proxy, TestRelay, contains, data, drain, name, noise};
use efema::wire::{Batch, Entry, ProblemCode, Watch};
use efema::{
    Bucket, Compression, Credentials, Cursor, Epoch, Error, Secret, StreamId, StreamName, Transport, WebDav, chain,
};
use lacodda_tear::{Cut, Direction, Tear};
use tokio::sync::Barrier;

/// The share the tests write to.
struct Settings {
    url: reqwest::Url,
    user: String,
    password: String,
    /// The folder's address, the user and the password of a login that only
    /// reads.
    reader: Option<(String, String, String)>,
}

impl Settings {
    fn from_env() -> Option<Self> {
        let Ok(url) = std::env::var("EFEMA_TEST_DAV") else {
            assert!(
                std::env::var_os("EFEMA_TEST_DAV_REQUIRED").is_none(),
                "EFEMA_TEST_DAV_REQUIRED is set, and EFEMA_TEST_DAV is not: no share to test against"
            );
            eprintln!("skipped: EFEMA_TEST_DAV is not set");
            return None;
        };
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("EFEMA_TEST_DAV needs {name}"));
        Some(Self {
            url: url.trim_end_matches('/').parse().expect("EFEMA_TEST_DAV is an address"),
            user: var("EFEMA_TEST_DAV_USER"),
            password: var("EFEMA_TEST_DAV_PASSWORD"),
            reader: Some(var("EFEMA_TEST_DAV_READER_USER"))
                .filter(|user| !user.is_empty())
                .map(|user| (var("EFEMA_TEST_DAV_READER"), user, var("EFEMA_TEST_DAV_READER_PASSWORD"))),
        })
    }

    /// The share, as a device that has not talked to it before reaches it.
    fn share(&self) -> WebDav {
        WebDav::new(self.url.as_str(), &self.user, &self.password).unwrap()
    }

    /// The share's address, without a `/` at the end.
    fn root(&self) -> &str {
        self.url.as_str().trim_end_matches('/')
    }

    /// The share, with a login that only reads it, if the server has one.
    fn for_reading(&self) -> Option<WebDav> {
        let Some((url, user, password)) = &self.reader else {
            eprintln!("skipped: EFEMA_TEST_DAV_READER_USER is empty - the server has one login");
            return None;
        };
        Some(WebDav::new(url, user, password).unwrap())
    }

    /// The share, reached through `proxy` on this machine.
    fn through(&self, proxy: SocketAddr) -> WebDav {
        let mut url = self.url.clone();
        url.set_ip_host(proxy.ip()).unwrap();
        url.set_port(Some(proxy.port())).unwrap();
        WebDav::new(url.as_str(), &self.user, &self.password).unwrap()
    }

    /// Where the share's server listens.
    fn upstream(&self) -> SocketAddr {
        self.url.socket_addrs(|| None).unwrap()[0]
    }

    /// A name no other test and no other run has used.
    fn fresh(&self, what: &str) -> StreamName {
        let mut bytes = [0u8; 6];
        getrandom::fill(&mut bytes).unwrap();
        let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        name(&format!("test-{what}-{suffix}"))
    }

    /// Asks the server directly, around efema: `method` on `path` below the
    /// share's folder.
    async fn ask(&self, method: &str, path: &str, depth: Option<&str>) -> (reqwest::StatusCode, Vec<u8>) {
        let url = format!("{}/{path}", self.root());
        let mut request = reqwest::Client::new()
            .request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), url)
            .basic_auth(&self.user, Some(&self.password));
        if let Some(depth) = depth {
            request = request.header("depth", depth);
        }
        let answer = request.send().await.unwrap();
        (answer.status(), answer.bytes().await.unwrap().to_vec())
    }

    /// Writes a file directly, around efema, over whatever is there.
    async fn write(&self, path: &str, body: Vec<u8>) {
        let request = reqwest::Client::new().put(format!("{}/{path}", self.root()));
        let answer = request.basic_auth(&self.user, Some(&self.password)).body(body).send().await.unwrap();
        assert!(answer.status().is_success(), "{path}: {}", answer.status());
    }
}

fn batch(entries: &[&[u8]], stream: Option<StreamId>) -> Batch {
    Batch { epoch: Epoch(1), entries: entries.iter().map(|e| e.to_vec()).collect(), stream, first: None }
}

/// Appends as an app does: what can pass by waiting is sent again. Nextcloud,
/// with a dozen requests at once on a runner's few cores, now and then answers
/// one with `500` or holds a name past the client's patience - nothing a test
/// of the order should fail for, as a batch sent again lands once. Also says
/// whether it was sent more than once: then who wrote it cannot be told.
async fn landed(share: &WebDav, stream: &StreamName, batch: &Batch) -> (efema::wire::Written, bool) {
    let mut refused = Vec::new();
    loop {
        match share.append(stream, batch).await {
            Ok(landed) => return (landed, !refused.is_empty()),
            Err(e) => {
                let error = Error::from(e);
                assert!(error.is_temporary() && refused.len() < 5, "after {refused:?}: {error:?}");
                refused.push(error.to_string());
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// Every entry of `stream`, read page by page through `transport` - each
/// entry checked to follow the one before it.
async fn everything(transport: &impl Transport, stream: &StreamName, page: usize) -> Vec<Entry> {
    let mut all: Vec<Entry> = Vec::new();
    let mut after: Option<Cursor> = None;
    loop {
        let read = transport.read(stream, after.as_ref(), page).await.unwrap();
        assert!(read.entries.len() <= page, "a page of {} entries, asked for {page}", read.entries.len());
        let mut previous = after.unwrap_or_else(|| Cursor::start(read.stream));
        for entry in &read.entries {
            assert_eq!(entry.seq, previous.seq + 1, "a gap before {}", entry.seq);
            assert_eq!(entry.hash, chain::link(&previous.hash, entry.seq, entry.epoch, &entry.data), "a broken link");
            previous = entry.cursor(read.stream);
        }
        all.extend(read.entries.iter().cloned());
        match read.cursor() {
            Some(cursor) if cursor.seq < read.head => after = Some(cursor),
            _ => return all,
        }
    }
}

fn texts(entries: &[Entry]) -> Vec<String> {
    entries.iter().map(|entry| String::from_utf8(entry.data.clone()).unwrap()).collect()
}

fn refusal(result: Result<impl std::fmt::Debug, efema::TransportError>) -> (ProblemCode, efema::wire::Problem) {
    match result {
        Err(efema::TransportError::Refused { problem, .. }) => (problem.code.clone(), *problem),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_sync_through_a_share() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("sync");
    let (laptop, phone) = (Device::new(), Device::new());
    let on_laptop = laptop.open(at.share(), stream.as_str(), 1).await;
    let sent = on_laptop.push([b"first".as_slice(), b"second"]).await.unwrap();
    assert_eq!((sent.items, sent.batches), (2, 1));

    let on_phone = phone.open(at.share(), stream.as_str(), 1).await;
    let received = drain(&on_phone).await;
    assert_eq!(data(&received), [b"first".as_slice(), b"second"]);
    assert!(received.iter().all(|r| !r.own && r.device == laptop.state.device()));
    assert_eq!(on_phone.key().id(), on_laptop.key().id());

    on_phone.push([b"from the phone"]).await.unwrap();
    assert!(on_laptop.wait(Duration::from_secs(30)).await.unwrap());
    let received = drain(&on_laptop).await;
    assert_eq!(data(&received), [b"first".as_slice(), b"second", b"from the phone"]);

    let report = on_laptop.doctor().await;
    assert!(report.problems().is_empty(), "{report}");
    assert_eq!(report.behind(), Some(0), "{report}");
    assert!(report.to_string().contains("reads and writes - no quota"), "{report}");
}

/// The order of a stream without anyone to keep it: writers at once, each
/// with no memory of the others, and every batch lands whole, on
/// consecutive positions, in one sequence that every reader reads the same.
/// The batches are large, so that a server which checks a condition when an
/// upload starts and writes when it ends - as Apache does with
/// `If-None-Match` - has all the time it needs to let two of them into one
/// place.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn writers_at_once_land_whole_batches_in_one_order() {
    let Some(at) = Settings::from_env() else { return };
    let at = Arc::new(at);
    let stream = at.fresh("busy");
    let id = at.share().append(&stream, &batch(&[b"start"], None)).await.unwrap().stream;

    const WRITERS: usize = 8;
    const BATCHES: usize = 4;
    let barrier = Arc::new(Barrier::new(WRITERS));
    let mut tasks = Vec::new();
    for writer in 0..WRITERS {
        let (at, stream, barrier) = (at.clone(), stream.clone(), barrier.clone());
        tasks.push(tokio::spawn(async move {
            let share = at.share();
            barrier.wait().await;
            let mut written = Vec::new();
            for number in 0..BATCHES {
                let entries: Vec<Vec<u8>> = (0..=(writer + number) % 3)
                    .map(|e| {
                        let mut entry = format!("w{writer} b{number} e{e} ").into_bytes();
                        entry.extend(noise(256 << 10, (writer * 100 + number * 10 + e) as u64));
                        entry
                    })
                    .collect();
                let batch = Batch { epoch: Epoch(1), entries: entries.clone(), stream: Some(id), first: None };
                let (landed, again) = landed(&share, &stream, &batch).await;
                assert!(!landed.repeated || again);
                assert_eq!(landed.last - landed.first + 1, entries.len() as u64);
                written.push((landed, entries));
            }
            written
        }));
    }
    let mut written = Vec::new();
    for task in tasks {
        written.extend(task.await.unwrap());
    }

    let all = everything(&at.share(), &stream, 7).await;
    let total: usize = written.iter().map(|(_, entries)| entries.len()).sum();
    assert_eq!(all.len(), 1 + total, "entries lost or written twice");
    for (landed, entries) in &written {
        let there: Vec<&[u8]> = (landed.first..=landed.last).map(|seq| all[seq as usize - 1].data.as_slice()).collect();
        let sent: Vec<&[u8]> = entries.iter().map(Vec::as_slice).collect();
        assert!(there == sent, "the batch at {}..{} is not whole there", landed.first, landed.last);
    }
    // A second reader, with pages of another length, reads the same.
    assert!(everything(&at.share(), &stream, 1000).await == all);
}

/// Devices that start one stream at the same moment start one stream: the
/// record is created once, and every device writes into it.
#[tokio::test(flavor = "multi_thread")]
async fn devices_creating_one_stream_at_once_share_it() {
    let Some(at) = Settings::from_env() else { return };
    for _ in 0..5 {
        let stream = at.fresh("created");
        let (one, other) = (at.share(), at.share());
        let (first, second) = (batch(&[b"from one"], None), batch(&[b"from the other"], None));
        let ((a, _), (b, _)) = tokio::join!(landed(&one, &stream, &first), landed(&other, &stream, &second));
        assert_eq!(a.stream, b.stream, "two incarnations of one name");
        let mut read = texts(&everything(&at.share(), &stream, 100).await);
        read.sort();
        assert_eq!(read, ["from one", "from the other"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_sent_again_lands_once() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("again");
    let first = batch(&[b"one", b"two"], None);
    let written = at.share().append(&stream, &first).await.unwrap();
    assert_eq!((written.first, written.last, written.repeated), (1, 2, false));

    // Sent again by a device that remembers nothing of the first sending.
    let again = at.share().append(&stream, &first).await.unwrap();
    assert_eq!((again.first, again.last, again.repeated), (1, 2, true));
    assert_eq!(again.stream, written.stream);

    // And after the stream has gone on: still where it landed.
    let id = written.stream;
    at.share().append(&stream, &batch(&[b"three"], Some(id))).await.unwrap();
    let named = Batch { stream: Some(id), ..first.clone() };
    let late = at.share().append(&stream, &named).await.unwrap();
    assert_eq!((late.first, late.last, late.repeated), (1, 2, true));

    // Sent at once, twice: one of the two writes it.
    let both = batch(&[b"four"], Some(id));
    let (one, other) = (at.share(), at.share());
    let (a, b) = tokio::join!(one.append(&stream, &both), other.append(&stream, &both));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!((a.first, a.last), (b.first, b.last));
    assert!(a.repeated != b.repeated, "{a:?} and {b:?}");

    assert_eq!(texts(&everything(&at.share(), &stream, 100).await), ["one", "two", "three", "four"]);
}

/// One batch sent from several places at once, among other writers: it
/// lands once, and every sending is told where.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_batch_sent_from_several_places_at_once_lands_once() {
    let Some(at) = Settings::from_env() else { return };
    let at = Arc::new(at);
    let stream = at.fresh("twins");
    let id = at.share().append(&stream, &batch(&[b"start"], None)).await.unwrap().stream;
    const TWINS: usize = 6;
    const OTHERS: usize = 3;
    for round in 0..6 {
        let twin = format!("twin {round}");
        let barrier = Arc::new(Barrier::new(TWINS + OTHERS));
        let mut tasks = Vec::new();
        for task in 0..TWINS + OTHERS {
            let (at, stream, barrier) = (at.clone(), stream.clone(), barrier.clone());
            let entry = if task < TWINS { twin.clone() } else { format!("other {round} {task}") };
            tasks.push(tokio::spawn(async move {
                let share = at.share();
                barrier.wait().await;
                let (written, again) = landed(&share, &stream, &batch(&[entry.as_bytes()], Some(id))).await;
                (task < TWINS, written, again)
            }));
        }
        let (mut twins, mut any_again) = (Vec::new(), false);
        for task in tasks {
            let (is_twin, written, again) = task.await.unwrap();
            if is_twin {
                twins.push(written);
                any_again |= again;
            }
        }
        let wrote = twins.iter().filter(|w| !w.repeated).count();
        assert!(wrote == 1 || (wrote == 0 && any_again), "round {round}: {twins:?}");
        assert!(twins.iter().all(|w| (w.first, w.last) == (twins[0].first, twins[0].last)), "round {round}: {twins:?}");
        let read = texts(&everything(&at.share(), &stream, 1000).await);
        assert_eq!(read.iter().filter(|text| **text == twin).count(), 1, "round {round}: {read:?}");
        assert_eq!(read[twins[0].first as usize - 1], twin);
    }
}

/// Whichever answer of an append the network loses - the record, the
/// listings, the offer, the folder made, the move into place - sending the
/// batch again writes it once, and the stream goes on without a gap. And
/// whichever request it tears on the way up, nothing half-written is read.
#[tokio::test(flavor = "multi_thread")]
async fn whichever_answer_is_lost_a_batch_sent_again_lands_once() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("torn");
    let id = at.share().append(&stream, &batch(&[b"start"], None)).await.unwrap().stream;
    let tear = Tear::start(at.upstream()).await.unwrap();
    let torn = at.through(tear.addr());
    torn.limits().await.unwrap();

    // One append, to learn how many bytes its requests and answers take.
    let (up, down) = (tear.passed(Direction::Up), tear.passed(Direction::Down));
    torn.append(&stream, &batch(&[b"measured"], Some(id))).await.unwrap();
    let (up, down) = (tear.passed(Direction::Up) - up, tear.passed(Direction::Down) - down);

    let mut expected = vec!["start".to_string(), "measured".to_string()];
    let cuts =
        (0..down).step_by((down / 30).max(1)).map(Cut::Down).chain((0..up).step_by((up / 30).max(1)).map(Cut::Up));
    for (number, cut) in cuts.enumerate() {
        let item = format!("item {number}");
        let one = batch(&[item.as_bytes()], Some(id));
        tear.cut(cut);
        let first = torn.append(&stream, &one).await;
        tear.disarm();
        // Again, from a device with no memory of the first try.
        let (again, _) = landed(&at.through(tear.addr()), &stream, &one).await;
        if let Ok(first) = first {
            assert!(again.repeated, "{cut:?}: sent twice, written twice");
            assert_eq!((again.first, again.last), (first.first, first.last));
        }
        expected.push(item);
    }
    assert!(tear.torn() >= 30, "the sweep tore {} connections", tear.torn());
    assert_eq!(texts(&everything(&at.share(), &stream, 1000).await), expected);
}

/// A reader that stopped inside a batch - its page cut by length or by
/// bytes - reads on from there, on a device that knows nothing of where the
/// batches begin.
#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_inside_a_batch_reads_on_from_there() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("inside");
    let ten: Vec<String> = (1..=10).map(|n| format!("entry {n}")).collect();
    let refs: Vec<&[u8]> = ten.iter().map(|t| t.as_bytes()).collect();
    let id = at.share().append(&stream, &batch(&refs, None)).await.unwrap().stream;
    at.share().append(&stream, &batch(&[b"entry 11", b"entry 12"], Some(id))).await.unwrap();

    let read = everything(&at.share(), &stream, 3).await;
    let mut expected = ten.clone();
    expected.extend(["entry 11".to_string(), "entry 12".to_string()]);
    assert_eq!(texts(&read), expected);

    // Larger than a page in bytes: two entries of 5 MiB, one page each.
    let large = at.fresh("large");
    let id = at.share().append(&large, &batch(&[b"small"], None)).await.unwrap().stream;
    let (a, b) = (noise(5 << 20, 1), noise(5 << 20, 2));
    at.share().append(&large, &batch(&[&a, &b, b"tail"], Some(id))).await.unwrap();
    let share = at.share();
    let first = share.read(&large, None, 100).await.unwrap();
    assert_eq!(first.entries.len(), 2, "a page holds at most 8 MiB of entries, and at least one");
    let second = share.read(&large, first.cursor().as_ref(), 100).await.unwrap();
    assert_eq!(second.entries.len(), 2);
    assert!(second.entries[0].data == b);
    assert_eq!(second.entries[1].data, b"tail");
    assert_eq!(second.head, 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_the_share_does_not_have_is_refused() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("cursors");
    let id = at.share().append(&stream, &batch(&[b"a", b"b", b"c"], None)).await.unwrap().stream;
    at.share().append(&stream, &batch(&[b"d"], Some(id))).await.unwrap();
    let all = everything(&at.share(), &stream, 100).await;
    let inside = all[1].cursor(id);
    let at_end = all[2].cursor(id);
    assert_eq!(texts(&at.share().read(&stream, Some(&inside), 100).await.unwrap().entries), ["c", "d"]);
    assert_eq!(texts(&at.share().read(&stream, Some(&at_end), 100).await.unwrap().entries), ["d"]);

    let (code, problem) = refusal(at.share().read(&stream, Some(&Cursor { seq: 5, ..at_end }), 100).await);
    assert_eq!((code, problem.head), (ProblemCode::CursorAhead, Some(4)));
    let wrong = all[3].hash;
    for cursor in
        [Cursor { hash: wrong, ..inside }, Cursor { hash: wrong, ..at_end }, Cursor { seq: 0, hash: wrong, stream: id }]
    {
        let (code, _) = refusal(at.share().read(&stream, Some(&cursor), 100).await);
        assert_eq!(code, ProblemCode::CursorDiverged, "{cursor}");
    }
    let other = StreamId::from_bytes([7; 16]);
    let (code, _) = refusal(at.share().read(&stream, Some(&Cursor::start(other)), 100).await);
    assert_eq!(code, ProblemCode::StreamReplaced);
    let (code, _) = refusal(at.share().append(&stream, &batch(&[b"e"], Some(other))).await);
    assert_eq!(code, ProblemCode::StreamReplaced);

    let missing = at.fresh("missing");
    let (code, _) = refusal(at.share().read(&missing, None, 100).await);
    assert_eq!(code, ProblemCode::StreamNotFound);
    let (code, _) = refusal(at.share().append(&missing, &batch(&[b"e"], Some(id))).await);
    assert_eq!(code, ProblemCode::StreamNotFound);
    assert_eq!(
        texts(&everything(&at.share(), &stream, 100).await),
        ["a", "b", "c", "d"],
        "a refused batch was written"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_in_an_older_epoch_is_refused() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("epochs");
    let newer = Batch { epoch: Epoch(2), ..batch(&[b"two"], None) };
    let id = at.share().append(&stream, &newer).await.unwrap().stream;
    let (code, problem) = refusal(at.share().append(&stream, &batch(&[b"one"], Some(id))).await);
    assert_eq!((code, problem.epoch), (ProblemCode::EpochBehind, Some(Epoch(2))));
    let raised = at.share().append(&stream, &Batch { epoch: Epoch(3), ..batch(&[b"three"], Some(id)) }).await.unwrap();
    assert_eq!(raised.epoch, Epoch(3));
    let page = at.share().read(&stream, None, 100).await.unwrap();
    assert_eq!((page.epoch, texts(&page.entries)), (Epoch(3), vec!["two".to_string(), "three".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_wakes_for_a_write_and_ends_without_one() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("wait");
    let id = at.share().append(&stream, &batch(&[b"one"], None)).await.unwrap().stream;
    let cursor = at.share().read(&stream, None, 100).await.unwrap().cursor().unwrap();
    let share = at.share();

    // A reader behind, or with nothing yet, is told at once.
    let started = Instant::now();
    let behind = share.wait(&[Watch { stream: stream.clone(), cursor: None }], Duration::from_secs(30)).await.unwrap();
    assert_eq!((behind.heads.len(), behind.heads[0].head, behind.heads[0].id), (1, 1, Some(id)));
    assert!(started.elapsed() < Duration::from_secs(5));

    // Nothing comes: the wait ends when its time does, with nothing.
    let watch = Watch { stream: stream.clone(), cursor: Some(cursor) };
    let started = Instant::now();
    assert!(share.wait(std::slice::from_ref(&watch), Duration::from_secs(2)).await.unwrap().heads.is_empty());
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(2) && waited < Duration::from_secs(5), "{waited:?}");

    // Another device writes: the wait wakes within a look of it, however
    // long the writing took.
    let writer = at.share();
    let writing = stream.clone();
    let written = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        writer.append(&writing, &batch(&[b"two"], Some(id))).await.unwrap();
        Instant::now()
    });
    let woken = share.wait(&[watch], Duration::from_secs(60)).await.unwrap();
    let woke = Instant::now();
    assert_eq!(woken.heads[0].head, 2);
    let late = woke.saturating_duration_since(written.await.unwrap());
    assert!(late < WebDav::POLL + Duration::from_secs(3), "{late:?} after it was written");

    // A stream no one has written: nothing to wake for.
    let quiet = Watch { stream: at.fresh("never"), cursor: None };
    assert!(share.wait(&[quiet], Duration::ZERO).await.unwrap().heads.is_empty());
}

/// What crosses the network to the share - and so everything its server can
/// keep - is sealed: every byte of every request and answer is searched for
/// what whoever runs it must never have.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_that_reaches_the_share_is_plaintext() {
    let Some(at) = Settings::from_env() else { return };
    let recorder = Proxy::start(at.upstream(), None).await;
    let stream = at.fresh("sealed");
    let (laptop, phone) = (Device::new(), Device::new());
    let marker = b"PLAINTEXT-MARKER-the-share-must-never-see";
    let on_laptop = laptop.open(at.through(recorder.addr), stream.as_str(), 1).await.with_compression(Compression::Off);
    on_laptop.push([marker.as_slice(), marker.as_slice()]).await.unwrap();
    on_laptop.change_passphrase(NEW_PASSPHRASE).await.unwrap();
    let on_phone = phone
        .try_open(at.through(recorder.addr), stream.as_str(), 1, Secret::Passphrase(NEW_PASSPHRASE))
        .await
        .unwrap();
    assert_eq!(drain(&on_phone).await.len(), 2);

    let traffic = recorder.bytes.lock().unwrap().clone();
    assert!(contains(&traffic, stream.as_str().as_bytes()), "the recorder saw nothing of the stream");
    let key: String = on_laptop.key().to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    for (what, secret) in [
        ("an item", marker.as_slice()),
        ("the passphrase", PASSPHRASE),
        ("the new passphrase", NEW_PASSPHRASE),
        ("the stream's key", on_laptop.key().to_bytes().as_slice()),
        ("the stream's key in hex", key.as_bytes()),
    ] {
        assert!(!contains(&traffic, secret), "{what} crossed to the share");
    }
}

/// What a share holds is what the reference page says: each object created
/// once a folder of its own holding it as `body`, the batches in folders by
/// their positions - and nothing is left where objects are filled.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_share_holds_is_layout_2_in_folders() {
    let Some(at) = Settings::from_env() else { return };
    let folder = at.fresh("layout");
    let share = WebDav::new(&format!("{}/{folder}", at.root()), &at.user, &at.password).unwrap();
    let stream = name("notes");
    let one = batch(&[b"a", b"b"], None);
    let id = share.append(&stream, &one).await.unwrap().stream;
    let two = batch(&[b"c"], Some(id));
    share.append(&stream, &two).await.unwrap();

    let (status, record) = at.ask("GET", &format!("{folder}/notes/stream/body"), None).await;
    assert_eq!(status, 200, "the record");
    let mut expected = vec![0xa2, 0x00, 0x50];
    expected.extend_from_slice(id.as_bytes());
    expected.extend_from_slice(&[0x01, 0x02]);
    assert_eq!(record, expected);
    for path in [
        format!("{folder}/.efema-probe/body"),
        format!("{folder}/notes/{id}/b/99999999999999/99/99/98/body"),
        format!("{folder}/notes/{id}/b/99999999999999/99/99/96/body"),
        format!("{folder}/notes/{id}/o/{}/00000000000000000001", one.key()),
        format!("{folder}/notes/{id}/o/{}/00000000000000000003", two.key()),
    ] {
        assert_eq!(at.ask("HEAD", &path, None).await.0, 200, "{path}");
    }
    for claim in [
        format!("{folder}/notes/c/0/"),
        format!("{folder}/notes/{id}/c/99999999999999999998-0/"),
        format!("{folder}/notes/{id}/c/99999999999999999996-0/"),
    ] {
        assert_eq!(at.ask("PROPFIND", &claim, Some("0")).await.0, 207, "{claim}");
    }
    let (status, listing) = at.ask("PROPFIND", &format!("{folder}/.efema-temp/"), Some("1")).await;
    let listing = String::from_utf8(listing).unwrap();
    assert_eq!(status, 207);
    assert_eq!(listing.matches("href>").count(), 2, "something was left behind: {listing}");
}

/// A stream efema made on a share before layout 2 stays in layout 1, and
/// goes on: read, written and joined as it was, by the releases that made it
/// too.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_made_in_layout_1_goes_on_in_it() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("flat");
    let id = StreamId::from_bytes(*b"an old stream...");
    for folder in [format!("{stream}/"), format!("{stream}/stream/")] {
        assert_eq!(at.ask("MKCOL", &folder, None).await.0, 201);
    }
    let record = [&[0xa2, 0x00, 0x50][..], id.as_bytes(), &[0x01, 0x01]].concat();
    at.write(&format!("{stream}/stream/body"), record).await;

    let share = at.share();
    let first = share.append(&stream, &batch(&[b"a", b"b"], None)).await.unwrap();
    assert_eq!((first.stream, first.first, first.last), (id, 1, 2));
    let half = share.read(&stream, None, 1).await.unwrap().cursor().unwrap();
    share.append(&stream, &batch(&[b"c"], Some(id))).await.unwrap();
    assert!(at.share().append(&stream, &batch(&[b"c"], Some(id))).await.unwrap().repeated);
    let (status, body) = at.ask("GET", &format!("{stream}/{id}/b/99999999999999999996/body"), None).await;
    assert_eq!((status.as_u16(), &body[..5]), (200, &[0xa3, 0x00, 0x03, 0x01, 0x58][..]));
    // Devices that know nothing: one that joins, and one inside a batch.
    assert_eq!(texts(&everything(&at.share(), &stream, 100).await), ["a", "b", "c"]);
    assert_eq!(texts(&at.share().read(&stream, Some(&half), 100).await.unwrap().entries), ["b", "c"]);
}

/// A device that starts asks for the newest batch's summary, not for the
/// batch: what it takes does not grow with what the last push held.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_with_nothing_new_is_light_whatever_the_newest_batch_holds() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("heavy");
    let id = at.share().append(&stream, &batch(&[b"start"], None)).await.unwrap().stream;
    at.share().append(&stream, &batch(&[&noise(1024 * 1024, 7)], Some(id))).await.unwrap();
    let head = at.share().read(&stream, None, 100).await.unwrap().cursor().unwrap();
    assert_eq!(head.seq, 2);

    let tear = Tear::start(at.upstream()).await.unwrap();
    let device = at.through(tear.addr());
    assert!(device.read(&stream, Some(&head), 100).await.unwrap().entries.is_empty());
    let down = tear.passed(Direction::Down);
    assert!(down < 64 * 1024, "{down} bytes to learn that nothing is new");
    // And it writes after it.
    let written = device.append(&stream, &batch(&[b"next"], Some(id))).await.unwrap();
    assert_eq!((written.first, written.repeated), (3, false));
    assert_eq!(everything(&at.share(), &stream, 100).await.len(), 3);
}

/// A stream a newer release laid out in a newer layout is not read as this
/// one, and the app is told to update.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_in_a_newer_layout_is_named_and_not_read() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("layout");
    let written = at.share().append(&stream, &batch(&[b"a"], None)).await.unwrap();
    let record = |format: u8| -> &'static [u8] {
        Box::leak([&[0xa2, 0x00, 0x50][..], written.stream.as_bytes(), &[0x01, format]].concat().into_boxed_slice())
    };
    let newer = Proxy::start(at.upstream(), Some((record(2), record(3)))).await;
    let read = at.through(newer.addr).read(&stream, None, 100).await.unwrap_err();
    assert!(newer.swapped(), "the proxy changed nothing");
    let error = Error::from(read);
    assert!(matches!(&error, Error::NewerFormat { seq: None, part: efema::Part::Layout, version: 3, .. }), "{error:?}");
}

/// A batch at a place it was not written for - whoever runs the share put
/// one over another - is not read.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_lies_elsewhere_than_it_says_is_not_believed() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("misplaced");
    let id = at.share().append(&stream, &batch(&[b"a", b"b"], None)).await.unwrap().stream;
    for text in [b"three", b"four."] {
        at.share().append(&stream, &batch(&[text], Some(id))).await.unwrap();
    }
    let body = |last: &str| format!("{stream}/{id}/b/99999999999999/99/99/{last}/body");
    let (status, four) = at.ask("GET", &body("95"), None).await;
    assert_eq!(status, 200);
    at.write(&body("96"), four).await;
    let read = at.share().read(&stream, None, 100).await;
    assert!(
        matches!(&read, Err(efema::TransportError::NotProtocol { reason, .. }) if reason.contains("starts at 4")),
        "{read:?}"
    );
}

/// A login the share lets read and not write: the device reads the stream,
/// and nothing it pushes is kept to be sent - nor can it start a stream.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_only_reads_pulls_and_keeps_nothing_to_send() {
    let Some(at) = Settings::from_env() else { return };
    let Some(for_reading) = at.for_reading() else { return };
    let for_reading = || for_reading.clone();
    let stream = at.fresh("reader");
    let on_laptop = Device::new().open(at.share(), stream.as_str(), 1).await;
    on_laptop.push([b"for everyone".as_slice()]).await.unwrap();

    assert!(!for_reading().limits().await.unwrap().write);
    let phone = Device::new();
    let on_phone = phone.open(for_reading(), stream.as_str(), 1).await;
    assert_eq!(data(&drain(&on_phone).await), [b"for everyone".as_slice()]);
    let refused = on_phone.push([b"from the phone".as_slice()]).await;
    assert!(matches!(refused, Err(Error::ReadOnly { .. })), "{refused:?}");
    assert!(on_phone.queue().await.unwrap().is_empty());
    let (code, _) = refusal(for_reading().append(&stream, &batch(&[b"x"], None)).await);
    assert_eq!(code, ProblemCode::Forbidden);

    let refused = phone.try_open(for_reading(), at.fresh("unborn").as_str(), 1, Secret::Passphrase(PASSPHRASE)).await;
    assert!(matches!(refused, Err(Error::ReadOnly { .. })), "{refused:?}");
    assert_eq!(everything(&at.share(), &stream, 100).await.len(), 2, "the key entry and one item");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_the_share_does_not_take_is_refused() {
    let Some(at) = Settings::from_env() else { return };
    let wrong = WebDav::new(at.url.as_str(), &at.user, "not the password").unwrap();
    let (code, _) = refusal(wrong.limits().await);
    assert_eq!(code, ProblemCode::Unauthorized);
    let refused = Device::new().try_open(wrong, at.fresh("wrong").as_str(), 1, Secret::Passphrase(PASSPHRASE)).await;
    assert!(matches!(refused, Err(Error::Unauthorized { .. })), "{refused:?}");
}

/// A share's folder that is not there yet is made with the first write, if
/// the one above it is; deeper than that, the address is more likely a
/// mistake than a wish, and nothing is made.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_is_not_there_is_made() {
    let Some(at) = Settings::from_env() else { return };
    let unmade = format!("{}/{}", at.root(), at.fresh("unmade"));
    let share = WebDav::new(&unmade, &at.user, &at.password).unwrap();
    assert!(share.limits().await.unwrap().write);
    let on_laptop = Device::new().open(share.clone(), "notes", 1).await;
    on_laptop.push([b"in a new folder".as_slice()]).await.unwrap();
    let on_phone = Device::new().open(share, "notes", 1).await;
    assert_eq!(data(&drain(&on_phone).await), [b"in a new folder".as_slice()]);

    let deeper =
        WebDav::new(&format!("{}/{}/and/deeper", at.root(), at.fresh("unmade")), &at.user, &at.password).unwrap();
    let (code, problem) = refusal(deeper.limits().await);
    assert_eq!(code, ProblemCode::NotFound, "{problem:?}");
}

/// A batch that says which position it starts at lands there or nowhere,
/// and the first batch of a copy makes the stream under the identity it
/// names - as on a relay.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_says_where_it_goes_lands_there_or_nowhere() {
    let Some(at) = Settings::from_env() else { return };
    let (stream, share) = (at.fresh("placed"), at.share());
    let one = batch(&[b"a", b"b"], None);
    let id = share.append(&stream, &one).await.unwrap().stream;
    let placed = |first| Batch { first: Some(first), ..batch(&[b"c"], Some(id)) };
    for wrong in [1, 2, 4] {
        let (code, problem) = refusal(share.append(&stream, &placed(wrong)).await);
        assert_eq!((code, problem.head), (ProblemCode::OutOfPlace, Some(2)), "at {wrong}");
    }
    let written = share.append(&stream, &placed(3)).await.unwrap();
    assert_eq!((written.first, written.repeated), (3, false));
    let again = share.append(&stream, &Batch { first: Some(9), stream: Some(id), ..one }).await.unwrap();
    assert_eq!((again.first, again.repeated), (1, true), "a batch the stream has is answered where it is");

    let copy = at.fresh("placed-copy");
    let ours = StreamId::from_bytes([0x42; 16]);
    for wrong in [None, Some(2)] {
        let (code, _) = refusal(share.append(&copy, &Batch { first: wrong, ..batch(&[b"x"], Some(ours)) }).await);
        assert_eq!(code, ProblemCode::StreamNotFound, "a batch at {wrong:?} made the stream");
    }
    let made = share.append(&copy, &Batch { first: Some(1), ..batch(&[b"x"], Some(ours)) }).await.unwrap();
    assert_eq!((made.stream, made.first), (ours, 1));
    let other = StreamId::from_bytes([0x43; 16]);
    let (code, _) = refusal(share.append(&copy, &Batch { first: Some(1), ..batch(&[b"y"], Some(other)) }).await);
    assert_eq!(code, ProblemCode::StreamReplaced);
}

/// The bucket of `tests/bucket.rs`, if the environment names one.
fn bucket() -> Option<Bucket> {
    let Ok(url) = std::env::var("EFEMA_TEST_BUCKET") else {
        assert!(
            std::env::var_os("EFEMA_TEST_BUCKET_REQUIRED").is_none(),
            "EFEMA_TEST_BUCKET_REQUIRED is set, and EFEMA_TEST_BUCKET is not: no bucket to test against"
        );
        eprintln!("the bucket left out: EFEMA_TEST_BUCKET is not set");
        return None;
    };
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("EFEMA_TEST_BUCKET needs {name}"));
    let region = std::env::var("EFEMA_TEST_BUCKET_REGION").unwrap_or_else(|_| "us-east-1".into());
    let credentials = Credentials::new(var("EFEMA_TEST_BUCKET_KEY"), var("EFEMA_TEST_BUCKET_SECRET"));
    Some(Bucket::new(&url, &region, credentials).unwrap())
}

/// A stream moved from a relay to a share, from there to a bucket and back
/// to a relay: each device reads on from its cursor wherever the stream
/// is, and a batch that landed before a move is known after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_moves_from_a_relay_to_a_share_to_a_bucket_and_back() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("moved");
    let relay = TestRelay::start().await;
    let (laptop, phone) = (Device::new(), Device::new());
    let on_laptop = laptop.open(relay.transport(), stream.as_str(), 1).await;
    on_laptop.push([b"one".as_slice(), b"two"]).await.unwrap();
    on_laptop.push([b"three".as_slice()]).await.unwrap();
    let on_phone = phone.open(relay.transport(), stream.as_str(), 1).await;
    assert_eq!(drain(&on_phone).await.len(), 3);

    let share = at.share();
    let copied = efema::copy(&relay.transport(), &share, &stream).await.unwrap();
    assert_eq!((copied.batches, copied.entries), (3, 4), "the key's entry and two pushes");
    assert_eq!(
        share.read(&stream, None, 100).await.unwrap(),
        relay.transport().read(&stream, None, 100).await.unwrap()
    );
    let on_laptop = laptop.open(share.clone(), stream.as_str(), 1).await;
    on_laptop.push([b"four".as_slice()]).await.unwrap();
    let on_phone = phone.open(share.clone(), stream.as_str(), 1).await;
    assert_eq!(data(&drain(&on_phone).await), [b"four".as_slice()]);

    // On to a bucket, if there is one; the share stays where it came from.
    let from = match bucket() {
        Some(bucket) => {
            let bucket = bucket.within(stream.as_str()).unwrap();
            let copied = efema::copy(&share, &bucket, &stream).await.unwrap();
            assert_eq!(copied.batches, 4);
            let on_laptop = laptop.open(bucket.clone(), stream.as_str(), 1).await;
            on_laptop.push([b"five".as_slice()]).await.unwrap();
            let on_phone = phone.open(bucket.clone(), stream.as_str(), 1).await;
            assert_eq!(data(&drain(&on_phone).await), [b"five".as_slice()]);
            // And back onto the share: what was written in the bucket since.
            let copied = efema::copy(&bucket, &share, &stream).await.unwrap();
            assert_eq!(copied.batches, 1, "the share had all but the bucket's last batch");
            share.clone()
        }
        None => share.clone(),
    };

    let back = TestRelay::start().await;
    let copied = efema::copy(&from, &back.transport(), &stream).await.unwrap();
    let all = from.read(&stream, None, 100).await.unwrap();
    assert_eq!(copied.cursor, all.cursor().unwrap());
    // The last batch sent again to where the stream is now, as a device
    // whose answer the share lost sends it: known there, and not written.
    let last = all.entries.last().unwrap();
    let again = Batch { epoch: last.epoch, entries: vec![last.data.clone()], stream: Some(all.stream), first: None };
    let written = back.transport().append(&stream, &again).await.unwrap();
    assert_eq!((written.first, written.repeated), (last.seq, true), "the relay does not know the share's batch");
    let on_laptop = laptop.open(back.transport(), stream.as_str(), 1).await;
    on_laptop.push([b"six".as_slice()]).await.unwrap();
    let on_phone = phone.open(back.transport(), stream.as_str(), 1).await;
    assert_eq!(data(&drain(&on_phone).await), [b"six".as_slice()]);
}

/// A server that answers every move with a success, whatever is at the
/// destination, would let two devices put two batches in one place. The
/// share finds that out by moving a folder onto one of its own twice, and
/// writes nothing. Not WebDAV at all, so it needs no share: it runs
/// everywhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_share_that_moves_onto_a_taken_name_is_not_written_to() {
    let moves = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = moves.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let seen = seen.clone();
        async move {
            match request.method().as_str() {
                "MOVE" => {
                    let to = request.headers().get("destination").unwrap().to_str().unwrap().to_string();
                    seen.lock().unwrap().push(to);
                    axum::http::StatusCode::CREATED
                }
                "MKCOL" | "PUT" => axum::http::StatusCode::CREATED,
                "DELETE" => axum::http::StatusCode::NO_CONTENT,
                _ => axum::http::StatusCode::NOT_FOUND,
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });

    let share = WebDav::new(&format!("http://{addr}/lying"), "me", "pw").unwrap();
    let refused = share.limits().await.unwrap_err();
    assert!(refused.to_string().contains("Overwrite: F"), "{refused}");
    let refused = share.append(&name("notes"), &batch(&[b"x"], None)).await.unwrap_err();
    assert!(matches!(refused, efema::TransportError::NotProtocol { .. }), "{refused}");
    let moves = moves.lock().unwrap().clone();
    let probe = format!("http://{addr}/lying/.efema-probe/");
    assert!(!moves.is_empty() && moves.iter().all(|to| *to == probe), "{moves:?}");
}
