//! A stream in an S3 bucket, against a real S3 over a real socket: in CI,
//! every service of the job `bucket`'s matrix; on a developer's machine,
//! any bucket.
//!
//! The bucket comes from the environment - `EFEMA_TEST_BUCKET` (its address
//! in either form, `http://127.0.0.1:9000/efema-test` or
//! `http://efema-test.localhost:9000`), `EFEMA_TEST_BUCKET_REGION`
//! (`us-east-1` if unset), `EFEMA_TEST_BUCKET_KEY` and
//! `EFEMA_TEST_BUCKET_SECRET`, and credentials to the same bucket that only
//! read it - `EFEMA_TEST_BUCKET_READER_KEY` and
//! `EFEMA_TEST_BUCKET_READER_SECRET` - and credentials that read and write
//! only under the prefix `prefixed/` of it - `EFEMA_TEST_BUCKET_PREFIXED_KEY`
//! and `EFEMA_TEST_BUCKET_PREFIXED_SECRET` - and the service's STS,
//! `EFEMA_TEST_BUCKET_STS` (`http://127.0.0.1:9000` for MinIO), which hands
//! out temporary credentials to the same bucket when asked with the first
//! key; empty, for a service that has none, the tests of temporary
//! credentials say they are skipped. Without a bucket these tests say they
//! are skipped and pass; with `EFEMA_TEST_BUCKET_REQUIRED` set they fail
//! instead, so no job of the matrix can go green without a bucket.
//!
//! `EFEMA_TEST_BUCKET_CONDITION` says what the service does with
//! `If-None-Match: *`, which the order of a stream stands on: `honoured`
//! (if unset), or `ignored` - a service that takes the header and writes
//! anyway. Against one that ignores it only
//! [`the_condition_is_probed_and_a_service_that_ignores_it_is_not_written_to`]
//! runs, and holds the bucket to writing nothing there; the rest say they
//! are skipped. Every test writes streams of its own, under fresh names.

mod common;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use common::{Device, NEW_PASSPHRASE, PASSPHRASE, Proxy, TestRelay, contains, data, drain, name, noise};
use efema::wire::{Batch, Entry, ProblemCode, Watch};
use efema::{
    Bucket, Compression, Credentials, CredentialsProvider, Cursor, Epoch, Error, Secret, StreamId, StreamName,
    Transport, chain,
};
use lacodda_tear::{Cut, Direction, Tear};
use sha2::{Digest, Sha256};
use tokio::sync::Barrier;

/// The bucket the tests write to.
struct Settings {
    url: reqwest::Url,
    region: String,
    id: String,
    secret: String,
    reader: (String, String),
    prefixed: (String, String),
    /// The service takes `If-None-Match` and ignores it.
    ignores_condition: bool,
}

/// The prefix the prefixed credentials reach, and nothing else.
const PREFIXED: &str = "prefixed";

impl Settings {
    /// The bucket, for a test that writes there: `None` when there is none
    /// to test against, or its service ignores the condition.
    fn from_env() -> Option<Self> {
        let at = Self::any()?;
        if at.ignores_condition {
            eprintln!("skipped: the service ignores If-None-Match, and the bucket writes nothing there");
            return None;
        }
        Some(at)
    }

    /// The bucket, whatever its service does with the condition.
    fn any() -> Option<Self> {
        let Ok(url) = std::env::var("EFEMA_TEST_BUCKET") else {
            assert!(
                std::env::var_os("EFEMA_TEST_BUCKET_REQUIRED").is_none(),
                "EFEMA_TEST_BUCKET_REQUIRED is set, and EFEMA_TEST_BUCKET is not: no bucket to test against"
            );
            eprintln!("skipped: EFEMA_TEST_BUCKET is not set");
            return None;
        };
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("EFEMA_TEST_BUCKET needs {name}"));
        let ignores_condition = match std::env::var("EFEMA_TEST_BUCKET_CONDITION").as_deref() {
            Err(_) | Ok("honoured") => false,
            Ok("ignored") => true,
            Ok(other) => panic!("EFEMA_TEST_BUCKET_CONDITION is `honoured` or `ignored`, not `{other}`"),
        };
        // Where nothing is written, nothing is read back with other
        // credentials.
        let pair = |id: &str, secret: &str| match ignores_condition {
            true => (String::new(), String::new()),
            false => (var(id), var(secret)),
        };
        Some(Self {
            url: url.parse().expect("EFEMA_TEST_BUCKET is an address"),
            region: std::env::var("EFEMA_TEST_BUCKET_REGION").unwrap_or_else(|_| "us-east-1".into()),
            id: var("EFEMA_TEST_BUCKET_KEY"),
            secret: var("EFEMA_TEST_BUCKET_SECRET"),
            reader: pair("EFEMA_TEST_BUCKET_READER_KEY", "EFEMA_TEST_BUCKET_READER_SECRET"),
            prefixed: pair("EFEMA_TEST_BUCKET_PREFIXED_KEY", "EFEMA_TEST_BUCKET_PREFIXED_SECRET"),
            ignores_condition,
        })
    }

    fn credentials(&self) -> Credentials {
        Credentials::new(&self.id, &self.secret)
    }

    /// The bucket, as a device that has not talked to it before reaches it.
    fn bucket(&self) -> Bucket {
        Bucket::new(self.url.as_str(), &self.region, self.credentials()).unwrap()
    }

    /// The bucket, with credentials that only read it.
    fn for_reading(&self) -> Bucket {
        Bucket::new(self.url.as_str(), &self.region, Credentials::new(&self.reader.0, &self.reader.1)).unwrap()
    }

    /// The bucket, with credentials that reach only under [`PREFIXED`] -
    /// at its root, as the credentials were handed out.
    fn prefixed(&self) -> Bucket {
        Bucket::new(self.url.as_str(), &self.region, Credentials::new(&self.prefixed.0, &self.prefixed.1)).unwrap()
    }

    /// The bucket, reached through `proxy` on this machine.
    fn through(&self, proxy: SocketAddr) -> Bucket {
        self.through_with(proxy, self.credentials())
    }

    /// The bucket, with whatever hands `credentials` out.
    fn with(&self, credentials: impl CredentialsProvider) -> Bucket {
        Bucket::new(self.url.as_str(), &self.region, credentials).unwrap()
    }

    /// The bucket, reached through `proxy` on this machine with whatever
    /// hands `credentials` out.
    fn through_with(&self, proxy: SocketAddr, credentials: impl CredentialsProvider) -> Bucket {
        let mut url = self.url.clone();
        // A bucket that is its own host keeps its name: the proxy is on this
        // machine, and so is every name under `localhost`.
        match self.own_host() {
            Some(_) => assert!(proxy.ip().is_loopback()),
            None => url.set_ip_host(proxy.ip()).unwrap(),
        }
        url.set_port(Some(proxy.port())).unwrap();
        Bucket::new(url.as_str(), &self.region, credentials).unwrap()
    }

    /// The bucket's host, if the address names the bucket by it.
    fn own_host(&self) -> Option<&str> {
        self.url.host_str().filter(|_| self.url.path() == "/")
    }

    /// Where the bucket's service listens.
    fn upstream(&self) -> SocketAddr {
        match self.own_host() {
            // Not a question for a resolver, here as in the library.
            Some(host) if host.ends_with(".localhost") => {
                (std::net::Ipv4Addr::LOCALHOST, self.url.port_or_known_default().unwrap()).into()
            }
            _ => self.url.socket_addrs(|| None).unwrap()[0],
        }
    }

    /// A stream name no other test and no other run has used.
    fn fresh(&self, what: &str) -> StreamName {
        let mut bytes = [0u8; 6];
        getrandom::fill(&mut bytes).unwrap();
        let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        name(&format!("test-{what}-{suffix}"))
    }
}

fn batch(entries: &[&[u8]], stream: Option<StreamId>) -> Batch {
    Batch { epoch: Epoch(1), entries: entries.iter().map(|e| e.to_vec()).collect(), stream, first: None }
}

/// Every entry of `stream`, read page by page by a device that knows nothing
/// of the bucket - each entry checked to follow the one before it.
async fn everything(at: &Settings, stream: &StreamName, page: usize) -> Vec<Entry> {
    let mut all: Vec<Entry> = Vec::new();
    let mut after: Option<Cursor> = None;
    loop {
        let read = at.bucket().read(stream, after.as_ref(), page).await.unwrap();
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
async fn two_devices_sync_through_a_bucket() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("sync");
    let (laptop, phone) = (Device::new(), Device::new());
    let on_laptop = laptop.open(at.bucket(), stream.as_str(), 1).await;
    let sent = on_laptop.push([b"first".as_slice(), b"second"]).await.unwrap();
    assert_eq!((sent.items, sent.batches), (2, 1));

    let on_phone = phone.open(at.bucket(), stream.as_str(), 1).await;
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

/// The two addresses a bucket has are one bucket: a stream begun at one goes
/// on at the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_is_the_same_at_both_addresses_of_the_bucket() {
    let Some(at) = Settings::from_env() else { return };
    let Ok(by_host) = std::env::var("EFEMA_TEST_BUCKET_BY_HOST") else {
        eprintln!("skipped: EFEMA_TEST_BUCKET_BY_HOST is not set");
        return;
    };
    let by_host = || Bucket::new(&by_host, &at.region, at.credentials()).unwrap();
    let stream = at.fresh("addresses");
    let id = at.bucket().append(&stream, &batch(&[b"a"], None)).await.unwrap().stream;
    assert_eq!(by_host().append(&stream, &batch(&[b"b"], Some(id))).await.unwrap().first, 2);
    assert!(at.bucket().append(&stream, &batch(&[b"b"], Some(id))).await.unwrap().repeated);
    assert_eq!(texts(&by_host().read(&stream, None, 100).await.unwrap().entries), ["a", "b"]);
    assert_eq!(texts(&everything(&at, &stream, 100).await), ["a", "b"]);
}

/// The order of a stream without anyone to keep it: writers at once, each
/// with no memory of the others, and every batch lands whole, on
/// consecutive positions, in one sequence that every reader reads the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn writers_at_once_land_whole_batches_in_one_order() {
    let Some(at) = Settings::from_env() else { return };
    let at = Arc::new(at);
    let stream = at.fresh("busy");
    let id = at.bucket().append(&stream, &batch(&[b"start"], None)).await.unwrap().stream;

    const WRITERS: usize = 8;
    const BATCHES: usize = 5;
    let barrier = Arc::new(Barrier::new(WRITERS));
    let mut tasks = Vec::new();
    for writer in 0..WRITERS {
        let (at, stream, barrier) = (at.clone(), stream.clone(), barrier.clone());
        tasks.push(tokio::spawn(async move {
            let bucket = at.bucket();
            barrier.wait().await;
            let mut written = Vec::new();
            for number in 0..BATCHES {
                let entries: Vec<Vec<u8>> =
                    (0..=(writer + number) % 4).map(|e| format!("w{writer} b{number} e{e}").into_bytes()).collect();
                let landed = bucket
                    .append(
                        &stream,
                        &Batch { epoch: Epoch(1), entries: entries.clone(), stream: Some(id), first: None },
                    )
                    .await
                    .unwrap();
                assert!(!landed.repeated);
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

    let all = everything(&at, &stream, 7).await;
    let total: usize = written.iter().map(|(_, entries)| entries.len()).sum();
    assert_eq!(all.len(), 1 + total, "entries lost or written twice");
    for (landed, entries) in &written {
        let there: Vec<&[u8]> = (landed.first..=landed.last).map(|seq| all[seq as usize - 1].data.as_slice()).collect();
        let sent: Vec<&[u8]> = entries.iter().map(Vec::as_slice).collect();
        assert_eq!(there, sent, "the batch at {}..{} is not whole there", landed.first, landed.last);
    }
    // A second reader, with pages of another length, reads the same.
    assert_eq!(everything(&at, &stream, 1000).await, all);
}

/// Devices that start one stream at the same moment start one stream: the
/// record is created once, and every device writes into it.
#[tokio::test(flavor = "multi_thread")]
async fn devices_creating_one_stream_at_once_share_it() {
    let Some(at) = Settings::from_env() else { return };
    for _ in 0..5 {
        let stream = at.fresh("created");
        let (one, other) = (at.bucket(), at.bucket());
        let (first, second) = (batch(&[b"from one"], None), batch(&[b"from the other"], None));
        let (a, b) = tokio::join!(one.append(&stream, &first), other.append(&stream, &second));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.stream, b.stream, "two incarnations of one name");
        let mut read = texts(&everything(&at, &stream, 100).await);
        read.sort();
        assert_eq!(read, ["from one", "from the other"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_sent_again_lands_once() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("again");
    let first = batch(&[b"one", b"two"], None);
    let written = at.bucket().append(&stream, &first).await.unwrap();
    assert_eq!((written.first, written.last, written.repeated), (1, 2, false));

    // Sent again by a device that remembers nothing of the first sending -
    // its answer lost, the app restarted.
    let again = at.bucket().append(&stream, &first).await.unwrap();
    assert_eq!((again.first, again.last, again.repeated), (1, 2, true));
    assert_eq!(again.stream, written.stream);

    // And after the stream has gone on: still where it landed.
    let id = written.stream;
    at.bucket().append(&stream, &batch(&[b"three"], Some(id))).await.unwrap();
    let named = Batch { stream: Some(id), ..first.clone() };
    let late = at.bucket().append(&stream, &named).await.unwrap();
    assert_eq!((late.first, late.last, late.repeated), (1, 2, true));

    // Sent at once, twice: one of the two writes it.
    let both = batch(&[b"four"], Some(id));
    let (one, other) = (at.bucket(), at.bucket());
    let (a, b) = tokio::join!(one.append(&stream, &both), other.append(&stream, &both));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!((a.first, a.last), (b.first, b.last));
    assert!(a.repeated != b.repeated, "{a:?} and {b:?}");

    assert_eq!(texts(&everything(&at, &stream, 100).await), ["one", "two", "three", "four"]);
}

/// One batch sent from several places at once - a send given up on as
/// stalled while its request still went through, and sent again - among
/// other writers: it lands once, and every sending is told where.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_batch_sent_from_several_places_at_once_lands_once() {
    let Some(at) = Settings::from_env() else { return };
    let at = Arc::new(at);
    let stream = at.fresh("twins");
    let id = at.bucket().append(&stream, &batch(&[b"start"], None)).await.unwrap().stream;
    const TWINS: usize = 6;
    const OTHERS: usize = 3;
    for round in 0..8 {
        let twin = format!("twin {round}");
        let barrier = Arc::new(Barrier::new(TWINS + OTHERS));
        let mut tasks = Vec::new();
        for task in 0..TWINS + OTHERS {
            let (at, stream, barrier) = (at.clone(), stream.clone(), barrier.clone());
            let entry = if task < TWINS { twin.clone() } else { format!("other {round} {task}") };
            tasks.push(tokio::spawn(async move {
                let bucket = at.bucket();
                barrier.wait().await;
                let written = bucket.append(&stream, &batch(&[entry.as_bytes()], Some(id))).await.unwrap();
                (task < TWINS, written)
            }));
        }
        let mut twins = Vec::new();
        for task in tasks {
            let (is_twin, written) = task.await.unwrap();
            if is_twin {
                twins.push(written);
            }
        }
        assert_eq!(twins.iter().filter(|w| !w.repeated).count(), 1, "round {round}: {twins:?}");
        assert!(twins.iter().all(|w| (w.first, w.last) == (twins[0].first, twins[0].last)), "round {round}: {twins:?}");
        let read = texts(&everything(&at, &stream, 1000).await);
        assert_eq!(read.iter().filter(|text| **text == twin).count(), 1, "round {round}: {read:?}");
        assert_eq!(read[twins[0].first as usize - 1], twin);
    }
}

/// Whichever answer of an append the network loses - the record, the
/// listings, the offer, the batch itself - sending the batch again writes it
/// once, and the stream goes on without a gap. And whichever request it
/// tears on the way up, nothing half-written is left.
#[tokio::test(flavor = "multi_thread")]
async fn whichever_answer_is_lost_a_batch_sent_again_lands_once() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("torn");
    let id = at.bucket().append(&stream, &batch(&[b"start"], None)).await.unwrap().stream;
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
        let again = at.through(tear.addr()).append(&stream, &one).await.unwrap_or_else(|e| panic!("{cut:?}: {e}"));
        if let Ok(first) = first {
            assert!(again.repeated, "{cut:?}: sent twice, written twice");
            assert_eq!((again.first, again.last), (first.first, first.last));
        }
        expected.push(item);
    }
    assert!(tear.torn() >= 30, "the sweep tore {} connections", tear.torn());
    assert_eq!(texts(&everything(&at, &stream, 1000).await), expected);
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
    let id = at.bucket().append(&stream, &batch(&refs, None)).await.unwrap().stream;
    at.bucket().append(&stream, &batch(&[b"entry 11", b"entry 12"], Some(id))).await.unwrap();

    let read = everything(&at, &stream, 3).await;
    let mut expected = ten.clone();
    expected.extend(["entry 11".to_string(), "entry 12".to_string()]);
    assert_eq!(texts(&read), expected);

    // Larger than a page in bytes: two entries of 5 MiB, one page each.
    let large = at.fresh("large");
    let id = at.bucket().append(&large, &batch(&[b"small"], None)).await.unwrap().stream;
    let (a, b) = (noise(5 << 20, 1), noise(5 << 20, 2));
    at.bucket().append(&large, &batch(&[&a, &b, b"tail"], Some(id))).await.unwrap();
    let bucket = at.bucket();
    let first = bucket.read(&large, None, 100).await.unwrap();
    assert_eq!(first.entries.len(), 2, "a page holds at most 8 MiB of entries, and at least one");
    let second = bucket.read(&large, first.cursor().as_ref(), 100).await.unwrap();
    assert_eq!(second.entries.len(), 2);
    assert_eq!(second.entries[0].data, b);
    assert_eq!(second.entries[1].data, b"tail");
    assert_eq!(second.head, 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_the_bucket_does_not_have_is_refused() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("cursors");
    let id = at.bucket().append(&stream, &batch(&[b"a", b"b", b"c"], None)).await.unwrap().stream;
    at.bucket().append(&stream, &batch(&[b"d"], Some(id))).await.unwrap();
    let all = everything(&at, &stream, 100).await;
    let inside = all[1].cursor(id);
    let at_end = all[2].cursor(id);
    assert_eq!(texts(&at.bucket().read(&stream, Some(&inside), 100).await.unwrap().entries), ["c", "d"]);
    assert_eq!(texts(&at.bucket().read(&stream, Some(&at_end), 100).await.unwrap().entries), ["d"]);

    let (code, problem) = refusal(at.bucket().read(&stream, Some(&Cursor { seq: 5, ..at_end }), 100).await);
    assert_eq!((code, problem.head), (ProblemCode::CursorAhead, Some(4)));
    // A real link, from another position.
    let wrong = all[3].hash;
    for cursor in
        [Cursor { hash: wrong, ..inside }, Cursor { hash: wrong, ..at_end }, Cursor { seq: 0, hash: wrong, stream: id }]
    {
        let (code, _) = refusal(at.bucket().read(&stream, Some(&cursor), 100).await);
        assert_eq!(code, ProblemCode::CursorDiverged, "{cursor}");
    }
    let other = StreamId::from_bytes([7; 16]);
    let (code, _) = refusal(at.bucket().read(&stream, Some(&Cursor::start(other)), 100).await);
    assert_eq!(code, ProblemCode::StreamReplaced);
    let (code, _) = refusal(at.bucket().append(&stream, &batch(&[b"e"], Some(other))).await);
    assert_eq!(code, ProblemCode::StreamReplaced);

    let missing = at.fresh("missing");
    let (code, _) = refusal(at.bucket().read(&missing, None, 100).await);
    assert_eq!(code, ProblemCode::StreamNotFound);
    let (code, _) = refusal(at.bucket().append(&missing, &batch(&[b"e"], Some(id))).await);
    assert_eq!(code, ProblemCode::StreamNotFound);
    assert_eq!(texts(&everything(&at, &stream, 100).await), ["a", "b", "c", "d"], "a refused batch was written");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_in_an_older_epoch_is_refused() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("epochs");
    let newer = Batch { epoch: Epoch(2), ..batch(&[b"two"], None) };
    let id = at.bucket().append(&stream, &newer).await.unwrap().stream;
    let (code, problem) = refusal(at.bucket().append(&stream, &batch(&[b"one"], Some(id))).await);
    assert_eq!((code, problem.epoch), (ProblemCode::EpochBehind, Some(Epoch(2))));
    let raised = at.bucket().append(&stream, &Batch { epoch: Epoch(3), ..batch(&[b"three"], Some(id)) }).await.unwrap();
    assert_eq!(raised.epoch, Epoch(3));
    let page = at.bucket().read(&stream, None, 100).await.unwrap();
    assert_eq!((page.epoch, texts(&page.entries)), (Epoch(3), vec!["two".to_string(), "three".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_wakes_for_a_write_and_ends_without_one() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("wait");
    let id = at.bucket().append(&stream, &batch(&[b"one"], None)).await.unwrap().stream;
    let cursor = at.bucket().read(&stream, None, 100).await.unwrap().cursor().unwrap();
    let bucket = at.bucket();

    // A reader behind, or with nothing yet, is told at once.
    let started = Instant::now();
    let behind = bucket.wait(&[Watch { stream: stream.clone(), cursor: None }], Duration::from_secs(30)).await.unwrap();
    assert_eq!((behind.heads.len(), behind.heads[0].head, behind.heads[0].id), (1, 1, Some(id)));
    assert!(started.elapsed() < Duration::from_secs(5));

    // Nothing comes: the wait ends when its time does, with nothing.
    let watch = Watch { stream: stream.clone(), cursor: Some(cursor) };
    let started = Instant::now();
    assert!(bucket.wait(std::slice::from_ref(&watch), Duration::from_secs(2)).await.unwrap().heads.is_empty());
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(2) && waited < Duration::from_secs(5), "{waited:?}");

    // Another device writes: the wait wakes within a look of it.
    let writer = at.bucket();
    let (writing, ready) = (stream.clone(), Duration::from_secs(1));
    tokio::spawn(async move {
        tokio::time::sleep(ready).await;
        writer.append(&writing, &batch(&[b"two"], Some(id))).await.unwrap();
    });
    let started = Instant::now();
    let woken = bucket.wait(&[watch], Duration::from_secs(30)).await.unwrap();
    assert_eq!(woken.heads[0].head, 2);
    assert!(started.elapsed() < ready + Bucket::POLL + Duration::from_secs(3), "{:?}", started.elapsed());

    // A stream no one has written: nothing to wake for.
    let quiet = Watch { stream: at.fresh("never"), cursor: None };
    assert!(bucket.wait(&[quiet], Duration::ZERO).await.unwrap().heads.is_empty());
}

/// What crosses the network to the bucket - and so everything the bucket
/// can keep - is sealed: every byte of every request and answer is
/// searched for what the bucket's owner must never have.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_that_reaches_the_bucket_is_plaintext() {
    let Some(at) = Settings::from_env() else { return };
    let recorder = Proxy::start(at.upstream(), None).await;
    let stream = at.fresh("sealed");
    let (laptop, phone) = (Device::new(), Device::new());
    let marker = b"PLAINTEXT-MARKER-the-bucket-must-never-see";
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
        ("the bucket's secret", at.secret.as_bytes()),
    ] {
        assert!(!contains(&traffic, secret), "{what} crossed to the bucket");
    }
}

/// A batch whose object says in its metadata one thing and holds another -
/// a writer with a bug, a service that lost a header - is not read as
/// either.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_that_says_one_thing_and_holds_another_is_not_believed() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("tampered");
    at.bucket().append(&stream, &batch(&[b"a", b"b"], None)).await.unwrap();
    let lying = Proxy::start(at.upstream(), Some((b"x-amz-meta-efema-last: 2\r", b"x-amz-meta-efema-last: 3\r"))).await;
    let read = at.through(lying.addr).read(&stream, None, 100).await;
    assert!(
        matches!(&read, Err(efema::TransportError::NotProtocol { reason, .. }) if reason.contains("metadata")),
        "{read:?}"
    );
    assert!(lying.swapped(), "the proxy changed nothing");
}

/// A stream a newer release laid out in a newer layout is not read as this
/// one, and the app is told to update - not to try again later.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_in_a_newer_layout_is_named_and_not_read() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("layout");
    let written = at.bucket().append(&stream, &batch(&[b"a"], None)).await.unwrap();
    let record = |format: u8| -> &'static [u8] {
        Box::leak([&[0xa2, 0x00, 0x50][..], written.stream.as_bytes(), &[0x01, format]].concat().into_boxed_slice())
    };
    let newer = Proxy::start(at.upstream(), Some((record(1), record(2)))).await;
    let read = at.through(newer.addr).read(&stream, None, 100).await.unwrap_err();
    assert!(newer.swapped(), "the proxy changed nothing");
    let error = Error::from(read);
    assert!(matches!(&error, Error::NewerFormat { seq: None, part: efema::Part::Layout, version: 2, .. }), "{error:?}");
    assert!(error.to_string().contains("is in layout 2, newer than this library reads"), "{error}");
}

/// Credentials the bucket lets read and not write: the device reads the
/// stream, and nothing it pushes is kept to be sent - nor can it start a
/// stream.
#[tokio::test(flavor = "multi_thread")]
async fn credentials_that_only_read_pull_and_keep_nothing_to_send() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("reader");
    let on_laptop = Device::new().open(at.bucket(), stream.as_str(), 1).await;
    on_laptop.push([b"for everyone".as_slice()]).await.unwrap();

    assert!(!at.for_reading().limits().await.unwrap().write);
    let phone = Device::new();
    let on_phone = phone.open(at.for_reading(), stream.as_str(), 1).await;
    assert_eq!(data(&drain(&on_phone).await), [b"for everyone".as_slice()]);
    let refused = on_phone.push([b"from the phone".as_slice()]).await;
    assert!(matches!(refused, Err(Error::ReadOnly { .. })), "{refused:?}");
    assert!(on_phone.queue().await.unwrap().is_empty());
    let (code, _) = refusal(at.for_reading().append(&stream, &batch(&[b"x"], None)).await);
    assert_eq!(code, ProblemCode::Forbidden);

    let refused =
        phone.try_open(at.for_reading(), at.fresh("unborn").as_str(), 1, Secret::Passphrase(PASSPHRASE)).await;
    assert!(matches!(refused, Err(Error::ReadOnly { .. })), "{refused:?}");
    assert_eq!(everything(&at, &stream, 100).await.len(), 2, "the key entry and one item");
}

#[tokio::test(flavor = "multi_thread")]
async fn credentials_the_bucket_does_not_take_are_refused() {
    let Some(at) = Settings::from_env() else { return };
    let wrong = Bucket::new(at.url.as_str(), &at.region, Credentials::new(&at.id, "not the secret")).unwrap();
    let (code, _) = refusal(wrong.limits().await);
    assert_eq!(code, ProblemCode::Unauthorized);
    let refused = Device::new().try_open(wrong, at.fresh("wrong").as_str(), 1, Secret::Passphrase(PASSPHRASE)).await;
    assert!(matches!(refused, Err(Error::Unauthorized { .. })), "{refused:?}");
}

/// Temporary credentials - an access key, its secret and a session token,
/// from the service's own STS - sync like the ones held for good. The secret
/// stays on the device; the token crosses in the one header S3 reads it
/// from, and nowhere else; and the key and secret without the token are not
/// taken, so the token is what the bucket let them in by.
#[tokio::test(flavor = "multi_thread")]
async fn temporary_credentials_sync_and_keep_their_secret_at_home() {
    let Some(at) = Settings::from_env() else { return };
    let Some(sts) = Sts::of(&at) else { return };
    let recorder = Proxy::start(at.upstream(), None).await;
    let stream = at.fresh("temporary");
    let (first, second) = (sts.assume_role().await, sts.assume_role().await);
    assert_ne!(first.id, at.id, "STS handed the long-lived key back");

    let laptop = at.through_with(recorder.addr, first.credentials());
    let on_laptop = Device::new().open(laptop.clone(), stream.as_str(), 1).await;
    on_laptop.push([b"signed for an hour".as_slice()]).await.unwrap();
    let on_phone = Device::new().open(at.through_with(recorder.addr, second.credentials()), stream.as_str(), 1).await;
    assert_eq!(data(&drain(&on_phone).await), [b"signed for an hour".as_slice()]);
    on_phone.push([b"and answered".as_slice()]).await.unwrap();
    assert_eq!(drain(&on_laptop).await.len(), 2);

    let traffic = recorder.bytes.lock().unwrap().clone();
    for secret in [&first.secret, &second.secret, &at.secret] {
        assert!(!contains(&traffic, secret.as_bytes()), "a secret crossed to the bucket");
    }
    for handed in [&first, &second] {
        let everywhere = count(&traffic, handed.token.as_bytes());
        let in_its_header = count(&traffic, format!("x-amz-security-token: {}\r\n", handed.token).as_bytes());
        assert!(in_its_header > 0, "no request carried the session token");
        assert_eq!(everywhere, in_its_header, "the session token crossed outside its header");
    }
    let printed = format!("{laptop:?} {laptop} {:?}", first.credentials());
    assert!(!printed.contains(&first.secret) && !printed.contains(&first.token), "{printed}");
    assert!(printed.contains(&first.id), "{printed}");

    // Without the token there is none to have been refused: what the service
    // says is what the device hears - that the credentials are not taken, or,
    // from RustFS, that the request is not valid.
    let without_token = at.with(Credentials::new(&first.id, &first.secret));
    let (code, _) = refusal(without_token.read(&stream, None, 10).await);
    let invalid = matches!(&code, ProblemCode::Other(c) if c == "InvalidRequest");
    assert!(code == ProblemCode::Unauthorized || invalid, "{code:?}");
}

/// The bucket stops taking the credentials a device holds - here a session
/// token it never knew, as it answers one that ran out or was revoked. The
/// same `Bucket` asks its provider again, signs the refused request with what
/// it is handed and goes on: one refusal crossed, and none after it.
#[tokio::test(flavor = "multi_thread")]
async fn credentials_the_bucket_stops_taking_are_replaced_on_the_same_bucket() {
    let Some(at) = Settings::from_env() else { return };
    let Some(sts) = Sts::of(&at) else { return };
    let recorder = Proxy::start(at.upstream(), None).await;
    let stream = at.fresh("replaced");
    let (provider, asked) = Asking::new(move |turn| {
        let sts = sts.clone();
        async move {
            let handed = sts.assume_role().await;
            // What says when it runs out would be replaced ahead of time:
            // these do not say.
            Ok(if turn == 1 { handed.not_taken() } else { handed.credentials() })
        }
    });
    let bucket = at.through_with(recorder.addr, provider);

    let written = bucket.append(&stream, &batch(&[b"one"], None)).await.unwrap();
    assert_eq!((written.first, written.last), (1, 1));
    assert_eq!(asked.load(Ordering::SeqCst), 2, "the provider was to be asked once more, after the refusal");
    assert_eq!(refusals(&recorder), 1, "one request was to be refused, and sent again");

    bucket.append(&stream, &batch(&[b"two"], Some(written.stream))).await.unwrap();
    let within = bucket.clone().within(PREFIXED).unwrap();
    within.append(&stream, &batch(&[b"under a prefix"], None)).await.unwrap();
    assert_eq!(texts(&bucket.read(&stream, None, 10).await.unwrap().entries), ["one", "two"]);
    assert_eq!(asked.load(Ordering::SeqCst), 2, "credentials the bucket takes were asked for again");
    assert_eq!(refusals(&recorder), 1);
}

/// Credentials nothing replaces - held as they are, or handed out the same
/// every time - are refused once and for what they are: the request is not
/// sent over and over.
#[tokio::test(flavor = "multi_thread")]
async fn credentials_nothing_replaces_are_refused_as_they_are() {
    let Some(at) = Settings::from_env() else { return };
    let recorder = Proxy::start(at.upstream(), None).await;
    let Some(sts) = Sts::of(&at) else { return };
    let handed = sts.assume_role().await;
    let stream = at.fresh("refused");

    let held = at.through_with(recorder.addr, handed.not_taken());
    let (code, _) = refusal(held.append(&stream, &batch(&[b"x"], None)).await);
    assert_eq!(code, ProblemCode::Unauthorized);
    assert_eq!(refusals(&recorder), 1, "refused credentials that nothing replaced were tried again");
    let refused = Device::new().try_open(held, stream.as_str(), 1, Secret::Passphrase(PASSPHRASE)).await;
    assert!(matches!(refused, Err(Error::Unauthorized { .. })), "{refused:?}");

    let before = refusals(&recorder);
    let same = handed.not_taken();
    let (provider, asked) = Asking::new(move |_| {
        let same = same.clone();
        async move { Ok(same) }
    });
    let (code, _) = refusal(at.through_with(recorder.addr, provider).read(&stream, None, 10).await);
    assert_eq!(code, ProblemCode::Unauthorized);
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(refusals(&recorder) - before, 1);
}

/// Credentials that say when they run out are replaced ahead of it: once
/// they have less than five minutes left the bucket asks for the next ones
/// before it signs, and no request is refused on the way. Ones with longer
/// to go are not asked for again.
#[tokio::test(flavor = "multi_thread")]
async fn credentials_about_to_run_out_are_replaced_before_a_request_is_refused() {
    let Some(at) = Settings::from_env() else { return };
    let Some(sts) = Sts::of(&at) else { return };
    let recorder = Proxy::start(at.upstream(), None).await;
    let stream = at.fresh("ahead");
    let ids = Arc::new(Mutex::new(Vec::new()));
    let handed_out = ids.clone();
    let (provider, asked) = Asking::new(move |turn| {
        let (sts, handed_out) = (sts.clone(), handed_out.clone());
        async move {
            let handed = sts.assume_role().await;
            handed_out.lock().unwrap().push(handed.id.clone());
            // The first ones are said to have a minute left; the ones after
            // them, the quarter of an hour they have.
            let left = if turn == 1 { Duration::from_secs(60) } else { handed.lasts };
            Ok(handed.credentials().until(SystemTime::now() + left))
        }
    });
    let bucket = at.through_with(recorder.addr, provider);

    let written = bucket.append(&stream, &batch(&[b"one"], None)).await.unwrap();
    let ids = ids.lock().unwrap().clone();
    assert!(ids.len() >= 2, "credentials with a minute left signed every request of an append");
    let traffic = recorder.bytes.lock().unwrap().clone();
    assert!(
        contains(&traffic, format!("Credential={}/", ids[ids.len() - 1]).as_bytes()),
        "the next ones signed nothing"
    );

    let settled = asked.load(Ordering::SeqCst);
    bucket.append(&stream, &batch(&[b"two"], Some(written.stream))).await.unwrap();
    assert_eq!(texts(&bucket.read(&stream, None, 10).await.unwrap().entries), ["one", "two"]);
    assert_eq!(asked.load(Ordering::SeqCst), settled, "credentials with minutes to spare were asked for again");
    assert_eq!(refusals(&recorder), 0, "a request was refused on the way");
}

/// A provider that cannot hand credentials out fails the request with its
/// own reason, before anything is sent - and the same `Bucket` works once
/// the provider does.
#[tokio::test(flavor = "multi_thread")]
async fn a_provider_that_fails_sends_nothing_and_is_asked_again() {
    let Some(at) = Settings::from_env() else { return };
    let Some(sts) = Sts::of(&at) else { return };
    let recorder = Proxy::start(at.upstream(), None).await;
    let stream = at.fresh("provider");
    let (provider, asked) = Asking::new(move |turn| {
        let sts = sts.clone();
        async move {
            if turn == 1 {
                return Err("the backend that hands credentials out is down".into());
            }
            Ok(sts.assume_role().await.credentials())
        }
    });
    let bucket = at.through_with(recorder.addr, provider);

    let failed = bucket.append(&stream, &batch(&[b"one"], None)).await.unwrap_err();
    assert!(matches!(&failed, efema::TransportError::Credentials { .. }), "{failed:?}");
    let source = std::error::Error::source(&failed).map(ToString::to_string);
    assert_eq!(source.as_deref(), Some("the backend that hands credentials out is down"));
    assert!(matches!(Error::from(failed), Error::Transport(_)), "not something to try again later");
    assert!(recorder.bytes.lock().unwrap().is_empty(), "a request went out with no credentials to sign it");

    bucket.append(&stream, &batch(&[b"one"], None)).await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

/// The real thing, at the pace the service sets: STS hands credentials out
/// for no less than a quarter of an hour, so this test takes that long and
/// runs only when asked to (`--ignored`; in CI, the job `bucket (credentials
/// run out)`). Credentials that ran out do not write. A bucket whose
/// provider says when they run out has the next ones before any request is
/// refused; one whose provider does not say is refused once, asks, and
/// writes - both without being made again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes the quarter of an hour that the shortest credentials of STS last"]
async fn credentials_that_ran_out_do_not_write_and_the_next_ones_do() {
    let Some(at) = Settings::from_env() else { return };
    let Some(sts) = Sts::of(&at) else { return };
    let stream = at.fresh("ran-out");
    let first = sts.assume_role().await;
    let handed_at = Instant::now();

    let held = at.with(first.credentials());
    let (telling, quiet) = (Proxy::start(at.upstream(), None).await, Proxy::start(at.upstream(), None).await);
    let provider = |says_when: bool| {
        let (sts, first) = (sts.clone(), first.clone());
        Asking::new(move |turn| {
            let (sts, first) = (sts.clone(), first.clone());
            async move {
                let handed = if turn == 1 { first } else { sts.assume_role().await };
                let credentials = handed.credentials();
                Ok(if says_when { credentials.until(handed.expires) } else { credentials })
            }
        })
    };
    let (says, said) = provider(true);
    let (silent, asked) = provider(false);
    let (ahead, behind) = (at.through_with(telling.addr, says), at.through_with(quiet.addr, silent));

    let written = held.append(&stream, &batch(&[b"while they last"], None)).await.unwrap();
    ahead.append(&stream, &batch(&[b"ahead"], Some(written.stream))).await.unwrap();
    behind.append(&stream, &batch(&[b"behind"], Some(written.stream))).await.unwrap();
    assert_eq!((said.load(Ordering::SeqCst), asked.load(Ordering::SeqCst)), (1, 1));

    tokio::time::sleep((first.lasts + Duration::from_secs(5)).saturating_sub(handed_at.elapsed())).await;

    let (code, problem) = refusal(held.append(&stream, &batch(&[b"too late"], Some(written.stream))).await);
    assert_eq!(code, ProblemCode::Unauthorized, "{problem:?}");
    let (code, _) = refusal(held.read(&stream, None, 10).await);
    assert_eq!(code, ProblemCode::Unauthorized);

    ahead.append(&stream, &batch(&[b"ahead again"], Some(written.stream))).await.unwrap();
    assert_eq!(said.load(Ordering::SeqCst), 2);
    assert_eq!(refusals(&telling), 0, "credentials known to have run out signed a request");

    behind.append(&stream, &batch(&[b"behind again"], Some(written.stream))).await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(refusals(&quiet), 1, "one request was to be refused, and sent again");

    assert_eq!(
        texts(&everything(&at, &stream, 100).await),
        ["while they last", "ahead", "behind", "ahead again", "behind again"]
    );
}

/// How many times `needle` is in `haystack`.
fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack.windows(needle.len()).filter(|window| *window == needle).count()
}

/// How many requests through `proxy` the bucket refused - for the
/// credentials, in these tests: `403` from most services, `400` from RustFS
/// for a session token.
fn refusals(proxy: &Proxy) -> usize {
    let traffic = proxy.bytes.lock().unwrap();
    [b"HTTP/1.1 400 ", b"HTTP/1.1 401 ", b"HTTP/1.1 403 "].iter().map(|status| count(&traffic, *status)).sum()
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// A provider that answers with `answer`, told which asking this is - the
/// first, the second - and counts them.
struct Asking<F> {
    answer: F,
    asked: Arc<AtomicUsize>,
}

impl<F> Asking<F> {
    fn new(answer: F) -> (Self, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        (Self { answer, asked: asked.clone() }, asked)
    }
}

impl<F, Answer> CredentialsProvider for Asking<F>
where
    F: Fn(usize) -> Answer + Send + Sync + 'static,
    Answer: Future<Output = Result<Credentials, Failure>> + Send,
{
    fn credentials(&self) -> impl Future<Output = Result<Credentials, Failure>> + Send {
        (self.answer)(self.asked.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

/// The STS of the bucket's service, asked the way an app's backend asks it:
/// `AssumeRole`, signed with the long-lived key, for credentials that last
/// as short as STS lets them.
#[derive(Clone)]
struct Sts {
    url: reqwest::Url,
    region: String,
    id: String,
    secret: String,
}

/// What STS handed out.
#[derive(Clone)]
struct Handed {
    id: String,
    secret: String,
    token: String,
    /// How long they last, counted from before they were asked for.
    lasts: Duration,
    expires: SystemTime,
}

impl Handed {
    fn credentials(&self) -> Credentials {
        Credentials::new(&self.id, &self.secret).with_token(&self.token)
    }

    /// The same key and secret with a session token the service never
    /// handed out - what a token is to it once it ran out or was revoked.
    fn not_taken(&self) -> Credentials {
        let mut token = self.token.clone();
        let last = token.pop().unwrap();
        token.push(if last == 'A' { 'B' } else { 'A' });
        Credentials::new(&self.id, &self.secret).with_token(token)
    }
}

impl Sts {
    /// The shortest STS hands credentials out for.
    const SHORTEST: Duration = Duration::from_secs(900);

    /// The STS beside the bucket - `None`, said to be skipped, where the
    /// service has none.
    fn of(at: &Settings) -> Option<Self> {
        let url = std::env::var("EFEMA_TEST_BUCKET_STS")
            .expect("EFEMA_TEST_BUCKET needs EFEMA_TEST_BUCKET_STS: the service's STS, or empty if it has none");
        if url.is_empty() {
            eprintln!("skipped: the service has no STS to hand out temporary credentials");
            return None;
        }
        Some(Self {
            url: url.parse().expect("EFEMA_TEST_BUCKET_STS is an address"),
            region: at.region.clone(),
            id: at.id.clone(),
            secret: at.secret.clone(),
        })
    }

    async fn assume_role(&self) -> Handed {
        let asked = SystemTime::now();
        let body = format!("Action=AssumeRole&Version=2011-06-15&DurationSeconds={}", Self::SHORTEST.as_secs());
        let host = match self.url.port() {
            Some(port) => format!("{}:{port}", self.url.host_str().unwrap()),
            None => self.url.host_str().unwrap().to_string(),
        };
        let seconds = asked.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
        let (date, time) = moment(seconds);
        let hash = |bytes: &[u8]| hex(&Sha256::digest(bytes));
        let canonical =
            format!("POST\n/\n\nhost:{host}\nx-amz-date:{time}\n\nhost;x-amz-date\n{}", hash(body.as_bytes()));
        let scope = format!("{date}/{}/sts/aws4_request", self.region);
        let to_sign = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{}", hash(canonical.as_bytes()));
        let mut key = hmac(format!("AWS4{}", self.secret).as_bytes(), date.as_bytes());
        for part in [self.region.as_str(), "sts", "aws4_request"] {
            key = hmac(&key, part.as_bytes());
        }
        let signature = hex(&hmac(&key, to_sign.as_bytes()));
        let answer = reqwest::Client::new()
            .post(self.url.clone())
            .header("x-amz-date", &time)
            .header("content-type", "application/x-www-form-urlencoded")
            .header(
                "authorization",
                format!(
                    "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders=host;x-amz-date, Signature={signature}",
                    self.id
                ),
            )
            .body(body)
            .send()
            .await
            .expect("STS is reached");
        let (status, text) = (answer.status(), answer.text().await.unwrap());
        assert!(status.is_success(), "STS answered {status}: {text}");
        let field = |name: &str| {
            let (open, close) = (format!("<{name}>"), format!("</{name}>"));
            let from = text.find(&open).unwrap_or_else(|| panic!("STS said no {name}: {text}")) + open.len();
            text[from..from + text[from..].find(&close).unwrap()].to_string()
        };
        Handed {
            id: field("AccessKeyId"),
            secret: field("SecretAccessKey"),
            token: field("SessionToken"),
            lasts: Self::SHORTEST,
            expires: asked + Self::SHORTEST,
        }
    }
}

/// A moment as a signature names it: its day, and its time.
fn moment(seconds: u64) -> (String, String) {
    // Howard Hinnant's `civil_from_days`.
    let z = (seconds / 86_400) as i64 + 719_468;
    let (era, of_era) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let date = format!("{year:04}{month:02}{day:02}");
    let of_day = seconds % 86_400;
    let time = format!("{date}T{:02}{:02}{:02}Z", of_day / 3600, of_day % 3600 / 60, of_day % 60);
    (date, time)
}

fn hmac(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner: [u8; 32] = Sha256::new().chain_update(block.map(|b| b ^ 0x36)).chain_update(message).finalize().into();
    Sha256::new().chain_update(block.map(|b| b ^ 0x5c)).chain_update(inner).finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A batch that says which position it starts at lands there or nowhere,
/// and the first batch of a copy makes the stream under the identity it
/// names - as on a relay.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_says_where_it_goes_lands_there_or_nowhere() {
    let Some(at) = Settings::from_env() else { return };
    let (stream, bucket) = (at.fresh("placed"), at.bucket());
    let one = batch(&[b"a", b"b"], None);
    let id = bucket.append(&stream, &one).await.unwrap().stream;
    let placed = |first| Batch { first: Some(first), ..batch(&[b"c"], Some(id)) };
    for wrong in [1, 2, 4] {
        let (code, problem) = refusal(bucket.append(&stream, &placed(wrong)).await);
        assert_eq!((code, problem.head), (ProblemCode::OutOfPlace, Some(2)), "at {wrong}");
    }
    let written = bucket.append(&stream, &placed(3)).await.unwrap();
    assert_eq!((written.first, written.repeated), (3, false));
    let again = bucket.append(&stream, &Batch { first: Some(9), stream: Some(id), ..one }).await.unwrap();
    assert_eq!((again.first, again.repeated), (1, true), "a batch the stream has is answered where it is");

    let copy = at.fresh("placed-copy");
    let ours = StreamId::from_bytes([0x42; 16]);
    for wrong in [None, Some(2)] {
        let (code, _) = refusal(bucket.append(&copy, &Batch { first: wrong, ..batch(&[b"x"], Some(ours)) }).await);
        assert_eq!(code, ProblemCode::StreamNotFound, "a batch at {wrong:?} made the stream");
    }
    let made = bucket.append(&copy, &Batch { first: Some(1), ..batch(&[b"x"], Some(ours)) }).await.unwrap();
    assert_eq!((made.stream, made.first), (ours, 1));
    let other = StreamId::from_bytes([0x43; 16]);
    let (code, _) = refusal(bucket.append(&copy, &Batch { first: Some(1), ..batch(&[b"y"], Some(other)) }).await);
    assert_eq!(code, ProblemCode::StreamReplaced);
}

/// Streams under a prefix are their own: the same name at the root and under
/// two prefixes is three streams.
#[tokio::test(flavor = "multi_thread")]
async fn streams_under_a_prefix_are_apart_from_the_root_and_from_each_other() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("apart");
    let buckets = [at.bucket(), at.bucket().within("apps/one").unwrap(), at.bucket().within("apps/two").unwrap()];
    let mut ids = Vec::new();
    for (bucket, text) in buckets.iter().zip([b"root".as_slice(), b"one", b"two"]) {
        let written = bucket.append(&stream, &batch(&[text], None)).await.unwrap();
        assert_eq!((written.first, written.repeated), (1, false), "{bucket} saw another's stream");
        ids.push(written.stream);
    }
    assert!(ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2], "{ids:?}");
    for (bucket, text) in buckets.iter().zip(["root", "one", "two"]) {
        let page = bucket.read(&stream, None, 10).await.unwrap();
        assert_eq!(texts(&page.entries), [text], "{bucket}");
    }
    // One prefix, however it is spelled.
    for same in [at.bucket().within("apps/one/").unwrap(), at.bucket().within("apps").unwrap().within("one").unwrap()] {
        assert_eq!(same.read(&stream, None, 10).await.unwrap().stream, ids[1], "{same}");
    }
}

/// Credentials that reach only under a prefix - the way one bucket is shared
/// between apps or people - sync there, and reach nothing outside it.
#[tokio::test(flavor = "multi_thread")]
async fn credentials_that_reach_only_a_prefix_sync_within_it() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("tenant");
    let mine = at.prefixed().within(PREFIXED).unwrap();
    assert!(mine.limits().await.unwrap().write, "the probe under the prefix was refused");
    let (laptop, phone) = (Device::new(), Device::new());
    let on_laptop = laptop.open(mine.clone(), stream.as_str(), 1).await;
    on_laptop.push([b"mine".as_slice()]).await.unwrap();
    let on_phone = phone.open(mine, stream.as_str(), 1).await;
    assert_eq!(data(&drain(&on_phone).await), [b"mine".as_slice()]);

    // The bucket's owner finds it under the prefix, and not at the root.
    let owner = at.bucket().within(PREFIXED).unwrap();
    assert_eq!(owner.read(&stream, None, 10).await.unwrap().stream, on_laptop.stream_id());
    let (code, _) = refusal(at.bucket().read(&stream, None, 10).await);
    assert_eq!(code, ProblemCode::StreamNotFound);

    // Outside it, the credentials neither write nor read - and are not
    // taken for credentials that only read.
    let outside = at.prefixed();
    let (code, _) = refusal(outside.limits().await);
    assert_eq!(code, ProblemCode::Forbidden);
    let (code, _) = refusal(outside.read(&at.fresh("outside"), None, 10).await);
    assert_eq!(code, ProblemCode::Forbidden);
}

/// A stream moved from a relay into a bucket, and from there to another
/// relay: each device reads on from its cursor wherever the stream is, and
/// a batch that landed before a move is known after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_moves_from_a_relay_to_a_bucket_and_back() {
    let Some(at) = Settings::from_env() else { return };
    let stream = at.fresh("moved");
    let relay = TestRelay::start().await;
    let (laptop, phone) = (Device::new(), Device::new());
    let on_laptop = laptop.open(relay.transport(), stream.as_str(), 1).await;
    on_laptop.push([b"one".as_slice(), b"two"]).await.unwrap();
    on_laptop.push([b"three".as_slice()]).await.unwrap();
    let on_phone = phone.open(relay.transport(), stream.as_str(), 1).await;
    assert_eq!(drain(&on_phone).await.len(), 3);

    let bucket = at.bucket().within("moved").unwrap();
    let copied = efema::copy(&relay.transport(), &bucket, &stream).await.unwrap();
    assert_eq!((copied.batches, copied.entries), (3, 4), "the key's entry and two pushes");
    assert_eq!(
        bucket.read(&stream, None, 100).await.unwrap(),
        relay.transport().read(&stream, None, 100).await.unwrap()
    );

    let on_laptop = laptop.open(bucket.clone(), stream.as_str(), 1).await;
    on_laptop.push([b"four".as_slice()]).await.unwrap();
    let on_phone = phone.open(bucket.clone(), stream.as_str(), 1).await;
    assert_eq!(data(&drain(&on_phone).await), [b"four".as_slice()]);

    let back = TestRelay::start().await;
    let copied = efema::copy(&bucket, &back.transport(), &stream).await.unwrap();
    let all = bucket.read(&stream, None, 100).await.unwrap();
    assert_eq!(copied.cursor, all.cursor().unwrap());
    // The last batch sent again to where the stream is now, as a device
    // whose answer the bucket lost sends it: known there, and not written.
    let last = all.entries.last().unwrap();
    let again = Batch { epoch: last.epoch, entries: vec![last.data.clone()], stream: Some(all.stream), first: None };
    let written = back.transport().append(&stream, &again).await.unwrap();
    assert_eq!((written.first, written.repeated), (last.seq, true), "the relay does not know the bucket's batch");
    let on_laptop = laptop.open(back.transport(), stream.as_str(), 1).await;
    on_laptop.push([b"five".as_slice()]).await.unwrap();
    let on_phone = phone.open(back.transport(), stream.as_str(), 1).await;
    assert_eq!(data(&drain(&on_phone).await), [b"five".as_slice()]);
}

/// What the service does with `If-None-Match: *`, held to what the run says
/// it does. One that keeps it is written to. One that takes the header and
/// writes anyway - Garage, as of 2.6 - lets the probe be created twice, and
/// the bucket finds that out and writes nothing there: no record and no
/// batch, through the transport or from a device. And on either, credentials
/// the service does not take are refused, not taken for ones that only read.
#[tokio::test(flavor = "multi_thread")]
async fn the_condition_is_probed_and_a_service_that_ignores_it_is_not_written_to() {
    let Some(at) = Settings::any() else { return };
    let wrong = at.with(Credentials::new(&at.id, "not the secret"));
    let (code, _) = refusal(wrong.limits().await);
    assert!(matches!(code, ProblemCode::Unauthorized | ProblemCode::Forbidden), "{code:?}");
    if !at.ignores_condition {
        assert!(at.bucket().limits().await.unwrap().write, "the probe found the condition ignored");
        return;
    }
    let stream = at.fresh("ignored");
    let refused = at.bucket().limits().await.unwrap_err();
    assert!(
        matches!(&refused, efema::TransportError::NotProtocol { reason, .. } if reason.contains("does not honour If-None-Match")),
        "{refused}"
    );
    let refused = at.bucket().append(&stream, &batch(&[b"x"], None)).await.unwrap_err();
    assert!(matches!(refused, efema::TransportError::NotProtocol { .. }), "{refused}");
    let refused = Device::new().try_open(at.bucket(), stream.as_str(), 1, Secret::Passphrase(PASSPHRASE)).await;
    assert!(matches!(&refused, Err(Error::Transport(efema::TransportError::NotProtocol { .. }))), "{refused:?}");
    let (code, _) = refusal(at.bucket().read(&stream, None, 10).await);
    assert_eq!(code, ProblemCode::StreamNotFound, "a stream was started where its order cannot be kept");
}

/// A bucket that is not there - its name mistyped - is refused: as not
/// there, or as not allowed where the service says no more (SeaweedFS, to
/// credentials that may not make buckets). It is never taken for a bucket
/// the credentials only read.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_that_is_not_there_is_not_taken_for_one_that_only_reads() {
    let Some(at) = Settings::from_env() else { return };
    let mut url = at.url.clone();
    match at.own_host().and_then(|host| host.split_once('.')) {
        Some((bucket, domain)) => url.set_host(Some(&format!("{bucket}-not-there.{domain}"))).unwrap(),
        None => url.set_path(&format!("{}-not-there", at.url.path().trim_end_matches('/'))),
    }
    for credentials in [at.credentials(), Credentials::new(&at.reader.0, &at.reader.1)] {
        let bucket = Bucket::new(url.as_str(), &at.region, credentials).unwrap();
        let (code, _) = refusal(bucket.limits().await);
        assert!(matches!(code, ProblemCode::NotFound | ProblemCode::Forbidden), "{code:?}");
        let refused =
            Device::new().try_open(bucket, at.fresh("nowhere").as_str(), 1, Secret::Passphrase(PASSPHRASE)).await;
        assert!(matches!(&refused, Err(Error::Transport(efema::TransportError::Refused { .. }))), "{refused:?}");
    }
}

/// A service that takes `If-None-Match` and ignores it - every PUT a
/// success - would let two devices put two batches in one place. The
/// bucket finds that out by creating one object twice, and writes nothing.
/// Not S3 at all, so it needs no bucket: it runs everywhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_that_lets_an_object_be_created_twice_is_not_written_to() {
    let puts = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = puts.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let seen = seen.clone();
        async move {
            if request.method() == axum::http::Method::PUT {
                seen.lock().unwrap().push(request.uri().path().to_string());
                return axum::http::StatusCode::OK;
            }
            axum::http::StatusCode::NOT_FOUND
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });

    let bucket = Bucket::new(&format!("http://{addr}/lying"), "us-east-1", Credentials::new("id", "secret")).unwrap();
    let refused = bucket.limits().await.unwrap_err();
    assert!(refused.to_string().contains("If-None-Match"), "{refused}");
    let refused = bucket.append(&name("notes"), &batch(&[b"x"], None)).await.unwrap_err();
    assert!(matches!(refused, efema::TransportError::NotProtocol { .. }), "{refused}");
    let puts = puts.lock().unwrap().clone();
    assert!(!puts.is_empty() && puts.iter().all(|path| path == "/lying/.efema-probe"), "{puts:?}");
}
