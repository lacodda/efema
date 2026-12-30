//! A stream kept as objects with nobody in between: in an S3 bucket, or on a
//! WebDAV share.
//!
//! The layout - which object holds what, and how a batch finds its place -
//! is one for every medium, in [`layout`]. What a medium gives it is a
//! [`Store`]: objects read whole, written over, created only if nothing is
//! there, and listed. Everything else - the order of a stream, a batch known
//! again, a cursor checked against the history, a wait - is [`Streams`],
//! written once for both.

pub(crate) mod layout;
pub(crate) mod xml;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use efema_proto::wire::{self, Batch, Head, Heads, Limits, Page, Problem, ProblemCode, Watch, Written};
use efema_proto::{Cursor, Epoch, Hash, StreamId, StreamName, chain, limits};
use reqwest::header::HeaderMap;
use reqwest::{RequestBuilder, StatusCode};
use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::Part;
use crate::http::Http;
use crate::stall::{STALL, Upload};
use crate::transport::TransportError;
use layout::{Laid, Layout, Once, Record, Stored, Summary};

/// How many places one batch may try before the append gives up: every
/// place it loses is a batch another writer put there, so this many is a
/// stream far busier than devices syncing make it.
const PLACES: usize = 64;

/// How many batches a store remembers between requests. A batch never
/// changes, so what was read of it once holds for good; the memory is only
/// bounded.
const REMEMBERED: usize = 4096;

/// How many batches past the newest one it knows a device looks for by name
/// before it asks for a listing: another device's push is usually one.
const STEPS: usize = 3;

/// How often a wait looks again: nothing in a bucket or on a share wakes a
/// device that waits.
pub(crate) const POLL: Duration = Duration::from_secs(5);

/// What a store's answers say a key may do, and how much: a bucket or a
/// share counts nothing a client could read and limits nothing a client
/// could hit, so the space has no quota (`u64::MAX`) and holds what it holds
/// (`used` is 0 - not counted). The rest are the protocol's defaults.
pub(crate) const LIMITS: Limits = Limits { write: true, quota: u64::MAX, used: 0, rate: u64::MAX, ..Limits::DEFAULT };

/// What a stream's layout needs of the medium it is kept on.
///
/// Keys are the layout's, below wherever the store was pointed. Every
/// object read back whole is one the layout created once.
pub(crate) trait Store: Send + Sync + 'static {
    /// What a person calls the medium: `bucket`, `share`.
    const NAME: &'static str;
    /// The condition a creation is refused by when something is there, as
    /// a person reading a refusal knows it.
    const CONDITION: &'static str;
    /// How a stream made here is laid out: the newest layout there is here.
    const LAYOUT: Layout;

    /// Where the store is, for people.
    fn base(&self) -> String;

    /// The object under `key`, whole; `None` when there is none.
    fn get(&self, key: &str) -> impl Future<Output = Result<Option<Object>, TransportError>> + Send;

    /// What can be learnt at least cost of the batch under `key`, laid out
    /// as `layout` and starting at `first`.
    fn glance(
        &self,
        key: &str,
        layout: Layout,
        first: u64,
    ) -> impl Future<Output = Result<Glance, TransportError>> + Send;

    /// Writes an offer: `key`, with nothing in it.
    fn offer(&self, key: &str) -> impl Future<Output = Result<(), TransportError>> + Send;

    /// Creates `object` with `body` if it is not there - so that two writers
    /// can never both. `summary` is the batch's, for a store that keeps it
    /// beside the body.
    fn create(
        &self,
        object: Once<'_>,
        body: Vec<u8>,
        summary: Option<Summary>,
    ) -> impl Future<Output = Result<Created, TransportError>> + Send;

    /// Creates `key` with `body` by the medium's own condition and nothing
    /// else: what a store puts in front of it to be surer than the medium
    /// must not answer for it when it is tried out.
    fn create_bare(&self, key: &str, body: Vec<u8>) -> impl Future<Output = Result<Created, TransportError>> + Send;

    /// The keys `depth` names below `prefix` - which ends with `/` - that
    /// come after `after`, in key order: at most `max`, or all of them.
    fn list(
        &self,
        prefix: &str,
        depth: usize,
        after: Option<&str>,
        max: Option<usize>,
    ) -> impl Future<Output = Result<Vec<String>, TransportError>> + Send;
}

/// An object read whole.
pub(crate) struct Object {
    pub(crate) body: Vec<u8>,
    /// The headers it was answered with, for a store that keeps a batch's
    /// summary beside it; `None` for one that keeps it only in the body.
    pub(crate) kept: Option<HeaderMap>,
}

/// What a store says of a batch without its body, when it can.
pub(crate) enum Glance {
    /// Nothing is there.
    Missing,
    /// It is there, and says this of itself, beside its body or at its start.
    Summary(Summary),
    /// It is there, and was read whole.
    Whole(Object),
}

/// How a creation went.
pub(crate) enum Created {
    Made,
    /// Something was there already.
    Taken,
}

/// An answer, read whole.
pub(crate) struct Answer {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Vec<u8>,
}

impl Answer {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

/// Sends `request`, made by `http` - with `body`, handed over a piece at a
/// time - and reads
/// the answer whole, giving up once nothing has moved on the connection for
/// [`STALL`]. `at` names the store in the errors.
pub(crate) async fn exchange(
    http: &Http,
    request: RequestBuilder,
    body: Option<Bytes>,
    at: &str,
) -> Result<Answer, TransportError> {
    let (request, pulse) = match body {
        Some(body) => {
            let pulse = http.pulse(STALL);
            // Of a body with nothing in it the HTTP client says nothing at
            // all, and Amazon S3 refuses a `PUT` with no length (`411`).
            let request = if body.is_empty() { request.header(reqwest::header::CONTENT_LENGTH, 0) } else { request };
            let upload = Upload::new(body, pulse.clone(), STALL);
            (request.body(reqwest::Body::wrap(upload)), pulse)
        }
        None => (request, http.pulse(STALL)),
    };
    let unreachable = |source: reqwest::Error| TransportError::Unreachable {
        at: at.to_string(),
        source: Box::new(source.without_url()),
    };
    let talk = async {
        let mut response = request.send().await.map_err(unreachable)?;
        pulse.beat(STALL);
        let status = response.status();
        let headers = response.headers().clone();
        let mut body = Vec::new();
        while let Some(piece) = response.chunk().await.map_err(unreachable)? {
            pulse.beat(STALL);
            body.extend_from_slice(&piece);
        }
        Ok(Answer { status, headers, body })
    };
    tokio::select! {
        answer = talk => answer,
        quiet = pulse.silence() => Err(TransportError::Stalled { at: at.to_string(), quiet }),
    }
}

/// A refusal in the protocol's terms, with nothing but its code and words.
pub(crate) fn problem(code: ProblemCode, message: String) -> Problem {
    Problem { code, message, head: None, epoch: None, limit: None, retry: None }
}

/// Streams kept in a [`Store`]: the protocol - append, read, wait - done by
/// the devices themselves.
pub(crate) struct Streams<S> {
    pub(crate) store: S,
    /// Set once the store was seen to refuse a second creation, and the
    /// credentials to write.
    probed: OnceCell<()>,
    known: Mutex<Known>,
}

/// What a store remembers of the batches it read: their summaries, and the
/// last one read whole - a page may end inside it, and the next one goes
/// on from there.
#[derive(Default)]
struct Known {
    summaries: BTreeMap<(StreamId, u64), Summary>,
    body: Option<(StreamId, Arc<Stored>)>,
}

/// A watched stream as a wait last looked at it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Seen {
    id: Option<StreamId>,
    head: u64,
}

/// Whether a watched stream is worth reading now - the relay's rule.
fn moved(watch: &Watch, seen: Seen) -> bool {
    match &watch.cursor {
        None => seen.head > 0,
        Some(cursor) => seen.id != Some(cursor.stream) || seen.head != cursor.seq,
    }
}

impl<S: Store> Streams<S> {
    pub(crate) fn new(store: S) -> Self {
        Self { store, probed: OnceCell::new(), known: Mutex::new(Known::default()) }
    }

    fn not_protocol(&self, reason: String) -> TransportError {
        TransportError::NotProtocol { at: self.store.base(), reason }
    }

    fn refusal(&self, code: ProblemCode, message: String) -> TransportError {
        TransportError::Refused { at: self.store.base(), problem: Box::new(problem(code, message)) }
    }

    fn refused(&self, problem: Problem) -> TransportError {
        TransportError::Refused { at: self.store.base(), problem: Box::new(problem) }
    }

    /// Whether the credentials write, checked by creating the probe object
    /// - twice, if it was not there: the second creation must be refused.
    ///
    /// A creation refused as not allowed is credentials that only read, if
    /// they read: a service may refuse everything as not allowed, and so
    /// answer credentials it does not take (Garage, for a wrong secret) or a
    /// bucket that is not there (SeaweedFS, to credentials that may not
    /// make one). The refusal of the read is the answer then.
    async fn probe(&self) -> Result<bool, TransportError> {
        let create = || self.store.create_bare(layout::PROBE, layout::PROBE_TEXT.as_bytes().to_vec());
        let first = match create().await {
            Ok(created) => created,
            Err(TransportError::Refused { problem, .. }) if problem.code == ProblemCode::Forbidden => {
                self.store.get(layout::PROBE).await?;
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        if matches!(first, Created::Made) && matches!(create().await?, Created::Made) {
            return Err(self.not_protocol(format!(
                "the {} let one object be created twice: it does not honour {}, and the order of a stream cannot be kept there",
                S::NAME,
                S::CONDITION
            )));
        }
        let _ = self.probed.set(());
        Ok(true)
    }

    /// Ready to write: probed once, and found writable.
    async fn writable(&self) -> Result<(), TransportError> {
        self.probed
            .get_or_try_init(|| async {
                match self.probe().await? {
                    true => Ok(()),
                    false => Err(self
                        .refusal(ProblemCode::Forbidden, format!("the credentials do not write to the {}", S::NAME))),
                }
            })
            .await
            .map(|_| ())
    }

    /// Which incarnation of `stream` the store has, if any.
    async fn record(&self, stream: &StreamName) -> Result<Option<Laid>, TransportError> {
        let Some(object) = self.store.get(&layout::record(stream)).await? else {
            return Ok(None);
        };
        let record: Record = wire::decode(&object.body)
            .map_err(|e| self.not_protocol(format!("the record of stream {stream} does not read: {e}")))?;
        if record.format > S::LAYOUT.number() {
            return Err(TransportError::NewerFormat {
                at: self.store.base(),
                stream: stream.clone(),
                part: Part::Layout,
                version: record.format,
            });
        }
        let layout = Layout::numbered(record.format).ok_or_else(|| {
            self.not_protocol(format!("stream {stream} is laid out in format {}, which none is", record.format))
        })?;
        Ok(Some(Laid { id: record.id, layout }))
    }

    /// Makes `stream` the incarnation `id` - or finds the one another
    /// device made first.
    async fn create_record(&self, stream: &StreamName, id: StreamId) -> Result<Laid, TransportError> {
        let record = Record { id, format: S::LAYOUT.number() };
        match self.store.create(Once::Record(stream), wire::encode(&record), None).await? {
            Created::Made => Ok(Laid { id, layout: S::LAYOUT }),
            Created::Taken => self
                .record(stream)
                .await?
                .ok_or_else(|| self.not_protocol(format!("the record of stream {stream} was there, and is not"))),
        }
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn remember(&self, id: StreamId, summary: Summary) {
        let mut known = self.known();
        if known.summaries.len() >= REMEMBERED {
            known.summaries.clear();
        }
        known.summaries.insert((id, summary.first), summary);
    }

    /// The batch under `key`, at `first`, read from its object: checked
    /// against its key, and against what the store keeps beside it.
    fn stored(&self, key: &str, layout: Layout, first: u64, object: Object) -> Result<Stored, TransportError> {
        let stored = Stored::decode(&object.body, layout)
            .map_err(|e| self.not_protocol(format!("{key} is not a batch: {e}")))?;
        // Its own summary - where it starts, ends, links to, what it is -
        // and the one kept beside it for everyone who only looks at that.
        let summary = stored.summary();
        match &object.kept {
            Some(headers) => {
                let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
                if Summary::from_headers(first, header) != Some(summary) {
                    return Err(self.not_protocol(format!("{key} says one thing in its metadata and holds another")));
                }
            }
            None if stored.first != first => {
                return Err(self.not_protocol(format!("{key} holds a batch that starts at {}", stored.first)));
            }
            None => {}
        }
        Ok(stored)
    }

    /// Keeps a batch read whole: its summary, and its body for the page
    /// that goes on inside it.
    fn keep(&self, id: StreamId, stored: Stored) -> Arc<Stored> {
        self.remember(id, stored.summary());
        let stored = Arc::new(stored);
        self.known().body = Some((id, stored.clone()));
        stored
    }

    /// The batch at `first`, as little of it as tells where it ends; `None`
    /// if there is none.
    async fn summary(&self, stream: &StreamName, of: Laid, first: u64) -> Result<Option<Summary>, TransportError> {
        if let Some(summary) = self.known().summaries.get(&(of.id, first)) {
            return Ok(Some(*summary));
        }
        let key = layout::batch(stream, of, first);
        match self.store.glance(&key, of.layout, first).await? {
            Glance::Missing => Ok(None),
            Glance::Summary(summary) if summary.first != first => {
                Err(self.not_protocol(format!("{key} holds a batch that starts at {}", summary.first)))
            }
            Glance::Summary(summary) => {
                self.remember(of.id, summary);
                Ok(Some(summary))
            }
            Glance::Whole(object) => {
                let stored = self.stored(&key, of.layout, first, object)?;
                Ok(Some(self.keep(of.id, stored).summary()))
            }
        }
    }

    /// The batch at `first`, whole; `None` if there is none.
    async fn fetch(&self, stream: &StreamName, of: Laid, first: u64) -> Result<Option<Arc<Stored>>, TransportError> {
        if let Some((known, stored)) = &self.known().body
            && *known == of.id
            && stored.first == first
        {
            return Ok(Some(stored.clone()));
        }
        let key = layout::batch(stream, of, first);
        let Some(object) = self.store.get(&key).await? else {
            return Ok(None);
        };
        let stored = self.stored(&key, of.layout, first, object)?;
        Ok(Some(self.keep(of.id, stored)))
    }

    /// The stream's newest batch, if it has any.
    ///
    /// The newest batch this device knows of is the newest there is when
    /// nothing is at the place after it: a place is only ever taken right
    /// after the last batch's last entry, and never given back. A few places
    /// on it looks the same way; further behind, or knowing none, it takes
    /// the first key of a listing.
    async fn newest(&self, stream: &StreamName, of: Laid) -> Result<Option<Summary>, TransportError> {
        let whole = (of.id, 0)..=(of.id, u64::MAX);
        let mut known = self.known().summaries.range(whole).next_back().map(|(_, summary)| *summary);
        for _ in 0..=STEPS {
            let Some(next) = known.and_then(|known| known.last.checked_add(1)) else { break };
            match self.summary(stream, of, next).await? {
                None => return Ok(known),
                Some(further) => known = Some(further),
            }
        }
        let prefix = layout::batches(stream, of.id);
        let Some(key) = self.store.list(&prefix, of.layout.depth(), None, Some(1)).await?.pop() else {
            return Ok(None);
        };
        self.listed(stream, of, &prefix, &key).await.map(Some)
    }

    /// The batch that holds position `seq`, if one does: the newest batch
    /// that starts at it or before it - the first key of a listing after the
    /// key of `seq + 1` - if it reaches that far.
    async fn holding(&self, stream: &StreamName, of: Laid, seq: u64) -> Result<Option<Summary>, TransportError> {
        let remembered = self
            .known()
            .summaries
            .range(..=(of.id, seq))
            .next_back()
            .filter(|((known, _), summary)| *known == of.id && summary.last >= seq)
            .map(|(_, summary)| *summary);
        if remembered.is_some() {
            return Ok(remembered);
        }
        let prefix = layout::batches(stream, of.id);
        let after = seq.checked_add(1).map(|next| layout::batch(stream, of, next));
        let Some(key) = self.store.list(&prefix, of.layout.depth(), after.as_deref(), Some(1)).await?.pop() else {
            return Ok(None);
        };
        let summary = self.listed(stream, of, &prefix, &key).await?;
        Ok((summary.last >= seq).then_some(summary))
    }

    /// The batch a listing named.
    async fn listed(&self, stream: &StreamName, of: Laid, prefix: &str, key: &str) -> Result<Summary, TransportError> {
        let first = layout::first_of(key, prefix, of.layout)
            .ok_or_else(|| self.not_protocol(format!("{key} is among the batches, and is not one")))?;
        self.summary(stream, of, first)
            .await?
            .ok_or_else(|| self.not_protocol(format!("{key} was listed, and is not there")))
    }

    /// Where the batch with `key` landed, if it did: at one of the places it
    /// was offered at.
    async fn landed(&self, stream: &StreamName, of: Laid, key: &Hash) -> Result<Option<Summary>, TransportError> {
        let prefix = layout::offers(stream, of.id, key);
        for offer in self.store.list(&prefix, 1, None, None).await? {
            let first = layout::offered_at(&offer, &prefix)
                .ok_or_else(|| self.not_protocol(format!("{offer} is among the offers, and is not one")))?;
            if let Some(summary) = self.summary(stream, of, first).await?
                && summary.key == *key
            {
                return Ok(Some(summary));
            }
        }
        Ok(None)
    }

    /// How a watched stream stands now. Looked at before: the next place
    /// only, unless something is there.
    async fn look(&self, stream: &StreamName, before: Option<Seen>) -> Result<Seen, TransportError> {
        let Some(of) = self.record(stream).await? else {
            return Ok(Seen { id: None, head: 0 });
        };
        if let Some(before) = before
            && before.id == Some(of.id)
            && self.summary(stream, of, before.head + 1).await?.is_none()
        {
            return Ok(before);
        }
        Ok(Seen { id: Some(of.id), head: self.newest(stream, of).await?.map_or(0, |newest| newest.last) })
    }

    /// The protocol's defaults, with no quota and nothing counted - and
    /// whether the credentials write, learnt by creating the probe object.
    pub(crate) async fn limits(&self) -> Result<Limits, TransportError> {
        Ok(Limits { write: self.probe().await?, ..LIMITS })
    }

    pub(crate) async fn append(&self, stream: &StreamName, batch: &Batch) -> Result<Written, TransportError> {
        if batch.entries.is_empty() {
            return Err(self.refusal(ProblemCode::BadRequest, "a batch has at least one entry".into()));
        }
        self.writable().await?;
        let of = match (self.record(stream).await?, batch.stream) {
            (Some(of), Some(expected)) if of.id != expected => {
                return Err(self.refusal(
                    ProblemCode::StreamReplaced,
                    format!("the batch expects stream {expected}, and {stream} is now stream {}", of.id),
                ));
            }
            (Some(of), _) => of,
            // A copy's first batch: the stream it copies, under its identity.
            (None, Some(expected)) if batch.first == Some(1) => {
                let of = self.create_record(stream, expected).await?;
                if of.id != expected {
                    return Err(self.refusal(
                        ProblemCode::StreamReplaced,
                        format!("the batch expects stream {expected}, and {stream} is now stream {}", of.id),
                    ));
                }
                of
            }
            (None, Some(expected)) => {
                return Err(self.refusal(
                    ProblemCode::StreamNotFound,
                    format!("there is no stream named {stream}, and the batch expects stream {expected}"),
                ));
            }
            (None, None) => {
                let mut bytes = [0; 16];
                getrandom::fill(&mut bytes).map_err(|e| TransportError::Unreachable {
                    at: "the system's random number generator".into(),
                    source: Box::new(e),
                })?;
                self.create_record(stream, StreamId::from_bytes(bytes)).await?
            }
        };
        // What a store takes never changes, so a batch it would refuse now
        // it refused when first sent: unlike on a relay, the size can be
        // looked at before the stream is.
        let size = wire::encode(batch).len() as u64;
        if size > LIMITS.body {
            let mut refusal = problem(
                ProblemCode::TooLarge,
                format!("the batch is {size} bytes, and a {} takes at most {} in one", S::NAME, LIMITS.body),
            );
            refusal.limit = Some(LIMITS.body);
            return Err(self.refused(refusal));
        }
        if let Some(entry) = batch.entries.iter().find(|entry| entry.len() as u64 > LIMITS.entry) {
            let mut refusal = problem(
                ProblemCode::TooLarge,
                format!(
                    "an entry of the batch is {} bytes, and a {} takes entries of at most {}",
                    entry.len(),
                    S::NAME,
                    LIMITS.entry
                ),
            );
            refusal.limit = Some(LIMITS.entry);
            return Err(self.refused(refusal));
        }

        let id = of.id;
        let key = batch.key();
        let mut stored = Stored {
            first: 0,
            previous: chain::genesis(&id),
            batch: Batch { epoch: batch.epoch, entries: batch.entries.clone(), stream: None, first: None },
        };
        let mut newest = self.newest(stream, of).await?;
        for _ in 0..PLACES {
            // A batch the stream has is answered, before the epoch is looked
            // at - and looked for after the head, every time: a batch at or
            // below the head seen was put after its offer, so the offer is
            // there to be found. Looked for first, a sending of the same batch
            // from elsewhere could land in between, and this one after it.
            if let Some(landed) = self.landed(stream, of, &key).await? {
                let epoch = newest.map_or(landed.epoch, |newest| newest.epoch.max(landed.epoch));
                return Ok(Written { stream: id, epoch, first: landed.first, last: landed.last, repeated: true });
            }
            let (after, epoch, previous) =
                newest.map_or((0, Epoch(0), chain::genesis(&id)), |n| (n.last, n.epoch, n.link));
            if let Some(first) = batch.first
                && first != after + 1
            {
                let mut refusal = problem(
                    ProblemCode::OutOfPlace,
                    format!("the batch is to start at position {first}, and the stream's next place is {}", after + 1),
                );
                refusal.head = Some(after);
                return Err(self.refused(refusal));
            }
            if batch.epoch < epoch {
                let mut refusal = problem(
                    ProblemCode::EpochBehind,
                    format!("the stream is at epoch {epoch}, and the batch was written in epoch {}", batch.epoch),
                );
                refusal.epoch = Some(epoch);
                return Err(self.refused(refusal));
            }
            stored.first = after + 1;
            stored.previous = previous;
            let summary = stored.summary();
            // The offer first: wherever the batch may land, an offer says so.
            self.store.offer(&layout::offer(stream, id, &key, stored.first)).await?;
            let place = Once::Batch(stream, of, stored.first);
            match self.store.create(place, stored.encode(of.layout), Some(summary)).await? {
                Created::Made => {
                    self.remember(id, summary);
                    return Ok(Written {
                        stream: id,
                        epoch: epoch.max(batch.epoch),
                        first: summary.first,
                        last: summary.last,
                        repeated: false,
                    });
                }
                // Another batch has the place - or this one, sent from
                // elsewhere, which the next round finds by its offer. The
                // stream went on at least to the place lost.
                Created::Taken => {
                    newest = match self.newest(stream, of).await? {
                        Some(now) if now.last >= stored.first => Some(now),
                        _ => Some(self.summary(stream, of, stored.first).await?.ok_or_else(|| {
                            self.not_protocol(format!("{} was taken, and is not there", place.key()))
                        })?),
                    };
                }
            }
        }
        Err(self.refusal(
            ProblemCode::RateLimited,
            format!("other writers took {PLACES} places in stream {stream} while this batch looked for one"),
        ))
    }

    pub(crate) async fn read(
        &self,
        stream: &StreamName,
        after: Option<&Cursor>,
        limit: usize,
    ) -> Result<Page, TransportError> {
        if !(1..=limits::PAGE_ENTRIES_MAX).contains(&limit) {
            return Err(self.refusal(
                ProblemCode::BadRequest,
                format!("a page is from 1 to {} entries", limits::PAGE_ENTRIES_MAX),
            ));
        }
        let of = self
            .record(stream)
            .await?
            .ok_or_else(|| self.refusal(ProblemCode::StreamNotFound, format!("there is no stream named {stream}")))?;
        let id = of.id;
        if let Some(cursor) = after
            && cursor.stream != id
        {
            return Err(self.refusal(
                ProblemCode::StreamReplaced,
                format!("the cursor belongs to stream {}, and {stream} is now stream {id}", cursor.stream),
            ));
        }
        let newest = self.newest(stream, of).await?;
        let (head, epoch) = newest.map_or((0, Epoch(0)), |newest| (newest.last, newest.epoch));

        // Where the reader stands, checked against the history there.
        let mut holder = None;
        let from = match after {
            None => 0,
            Some(cursor) => {
                if cursor.seq > head {
                    let mut refusal = problem(
                        ProblemCode::CursorAhead,
                        format!("the cursor is at position {}, past the stream's last position {head}", cursor.seq),
                    );
                    refusal.head = Some(head);
                    return Err(self.refused(refusal));
                }
                let link = if cursor.seq == 0 {
                    chain::genesis(&id)
                } else {
                    let found = self.holding(stream, of, cursor.seq).await?.ok_or_else(|| {
                        self.not_protocol(format!("position {} of {stream} is in no batch", cursor.seq))
                    })?;
                    holder = Some(found);
                    if found.last == cursor.seq {
                        found.link
                    } else {
                        let stored = self.fetch(stream, of, found.first).await?.ok_or_else(|| {
                            self.not_protocol(format!("the batch at {} of {stream} was there, and is not", found.first))
                        })?;
                        stored.links().find(|(seq, ..)| *seq == cursor.seq).map(|(_, link, _)| link).ok_or_else(
                            || self.not_protocol(format!("the batch at {} does not reach {}", found.first, cursor.seq)),
                        )?
                    }
                };
                if link != cursor.hash {
                    return Err(self.refusal(
                        ProblemCode::CursorDiverged,
                        format!("the stream's history at position {} is not the one the cursor holds", cursor.seq),
                    ));
                }
                cursor.seq
            }
        };

        let mut entries = Vec::new();
        let mut bytes = 0;
        let mut next = from + 1;
        // The reader's own batch, if it stopped inside one; else the one
        // starting right after it.
        let mut start = match holder {
            Some(holder) if next <= holder.last => holder.first,
            _ => next,
        };
        'page: while next <= head && entries.len() < limit {
            let stored = self.fetch(stream, of, start).await?.ok_or_else(|| {
                self.not_protocol(format!("stream {stream} has no batch at {start}, below its last position {head}"))
            })?;
            for entry in stored.entries_from(next) {
                if entries.len() == limit || (!entries.is_empty() && bytes + entry.data.len() > limits::PAGE_BYTES) {
                    break 'page;
                }
                bytes += entry.data.len();
                next = entry.seq + 1;
                entries.push(entry);
            }
            start = stored.summary().last + 1;
        }
        Ok(Page { stream: id, epoch, head, entries })
    }

    pub(crate) async fn wait(&self, watches: &[Watch], timeout: Duration) -> Result<Heads, TransportError> {
        let bad = |message: String| self.refusal(ProblemCode::BadRequest, message);
        if watches.is_empty() {
            return Err(bad("a wait names at least one stream to watch".into()));
        }
        if watches.len() > limits::WATCHES_MAX {
            return Err(bad(format!("a wait watches at most {} streams", limits::WATCHES_MAX)));
        }
        if let Some((twice, _)) =
            watches.iter().enumerate().find(|(i, watch)| watches[..*i].iter().any(|w| w.stream == watch.stream))
        {
            return Err(bad(format!("stream {} is watched twice", watches[twice].stream)));
        }
        if timeout > limits::WAIT_MAX {
            return Err(bad(format!("a wait lasts at most {} s", limits::WAIT_MAX.as_secs())));
        }
        let deadline = Instant::now() + timeout;
        let mut seen = Vec::with_capacity(watches.len());
        for watch in watches {
            seen.push(self.look(&watch.stream, None).await?);
        }
        loop {
            let heads: Vec<Head> = watches
                .iter()
                .zip(&seen)
                .filter(|(watch, seen)| moved(watch, **seen))
                .map(|(watch, seen)| Head { stream: watch.stream.clone(), id: seen.id, head: seen.head })
                .collect();
            let now = Instant::now();
            if !heads.is_empty() || now >= deadline {
                return Ok(Heads { heads });
            }
            tokio::time::sleep(POLL.min(deadline - now)).await;
            for (watch, seen) in watches.iter().zip(seen.iter_mut()) {
                *seen = self.look(&watch.stream, Some(*seen)).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_announces_no_quota_and_counts_nothing() {
        assert_eq!((LIMITS.quota, LIMITS.used, LIMITS.rate), (u64::MAX, 0, u64::MAX));
        assert_eq!(LIMITS.body, Limits::DEFAULT.body);
        assert_eq!(LIMITS.entry, Limits::DEFAULT.entry);
    }
}
