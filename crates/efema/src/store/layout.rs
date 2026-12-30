//! Where a stream lives in a bucket or on a WebDAV share, object by object,
//! and what each object holds. The keys are below wherever the store was
//! pointed - a bucket's root, a prefix in it (`apps/notes/` before each), or
//! a share's folder.
//!
//! ```text
//! .efema-probe                          efema's check that the store refuses to create an object twice
//! <stream>/stream                       the stream's incarnation: its identity and layout, created once
//! <stream>/<id>/b/<first, from nines>   a batch, under the position of its first entry
//! <stream>/<id>/o/<batch key>/<first>   an offer: the batch was put at that position
//! ```
//!
//! A batch is created under its first position only if no object is there
//! yet, so two batches can never take one place, and the next place is
//! always the one after the last batch's last entry: a stream has no gaps and
//! no batch in half, with no transaction and no one in between. The
//! position's digits are written from nine - each digit `d` as `9 - d` - so
//! a listing, which goes in the order of the keys, starts from the newest
//! batch: the newest one, or the one that holds any position, is the first
//! key of one listing.
//!
//! An offer is written before every attempt to put a batch in a place. A
//! batch can only be where one of its offers says, so a batch sent again -
//! its answer lost on the way back - is found by its key, and not written
//! twice.
//!
//! A bucket creates an object only if none is there with `If-None-Match: *`.
//! A share has no such write it can be held to, so there each object created
//! once - the probe, the record, a batch - is a collection under its key,
//! holding the object as [`BODY`]: filled under [`TEMP`], where nothing
//! reads, and moved into place whole (`MOVE` with `Overwrite: F`), by one
//! writer at a time, who has claimed it ([`Once::claim`]). The offers are
//! plain files on a share as in a bucket.
//!
//! A bucket's listing starts wherever it is told to and ends after one key.
//! A share lists a folder whole, so a stream made on one has its batches in
//! folders of at most a hundred, and each batch starts with its summary, as
//! a bucket keeps it in the object's metadata ([`Layout::Folders`]).

use efema_proto::wire::{self, Batch, Entry};
use efema_proto::{Epoch, Hash, StreamId, StreamName, chain};
use minicbor::{Decode, Encode};

/// The object efema creates twice to see the second creation refused.
pub(crate) const PROBE: &str = ".efema-probe";

/// What the probe holds, for whoever comes across it in the bucket or on the
/// share.
pub(crate) const PROBE_TEXT: &str = "efema creates this object again from time to time, to check that it cannot be created twice: \
     the order of every stream here stands on that.\n";

/// On a share, the file in an object's collection that holds the object.
pub(crate) const BODY: &str = "body";

/// On a share, where an object is filled before it is moved into place.
pub(crate) const TEMP: &str = ".efema-temp";

/// How the objects of a stream are laid out: what its record says, and what
/// it stays in for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layout {
    /// 1: the batches side by side. A bucket's streams, and those efema made
    /// on a share before 0.15.
    Flat,
    /// 2: the batches in folders, each with its summary first. A share's.
    Folders,
}

impl Layout {
    /// The layout a record names by its number.
    pub(crate) fn numbered(format: u32) -> Option<Self> {
        match format {
            1 => Some(Self::Flat),
            2 => Some(Self::Folders),
            _ => None,
        }
    }

    pub(crate) fn number(self) -> u32 {
        match self {
            Self::Flat => 1,
            Self::Folders => 2,
        }
    }

    /// How many names deep below `b/` a batch is.
    pub(crate) fn depth(self) -> usize {
        match self {
            Self::Flat => 1,
            Self::Folders => CUTS.len() + 1,
        }
    }

    /// Where below `b/` the batch is whose first entry is at `first`.
    fn place(self, first: u64) -> String {
        let digits = from_nines(first);
        match self {
            Self::Flat => digits,
            Self::Folders => {
                let mut place = String::with_capacity(DIGITS + CUTS.len());
                let mut from = 0;
                for cut in CUTS {
                    place.push_str(&digits[from..cut]);
                    place.push('/');
                    from = cut;
                }
                place + &digits[from..]
            }
        }
    }
}

/// An incarnation of a stream: whose objects are meant, and how they lie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Laid {
    pub(crate) id: StreamId,
    pub(crate) layout: Layout,
}

/// The digits of a position in a key: as many as the largest one has.
const DIGITS: usize = 20;

/// Where the digits are cut into folders: a folder holds the batches that
/// start within a hundred positions, the one above it ten thousand, and the
/// one above that a million. A device that knows nothing of a stream finds
/// its newest batch in four listings of at most a hundred names, and one
/// more name in the first for each million entries.
const CUTS: [usize; 3] = [14, 16, 18];

/// The stream's record.
pub(crate) fn record(stream: &StreamName) -> String {
    format!("{stream}/stream")
}

/// Where the batches of an incarnation are.
pub(crate) fn batches(stream: &StreamName, id: StreamId) -> String {
    format!("{stream}/{id}/b/")
}

/// The batch whose first entry is at `first`.
pub(crate) fn batch(stream: &StreamName, of: Laid, first: u64) -> String {
    format!("{}{}", batches(stream, of.id), of.layout.place(first))
}

/// The position a batch's key puts its first entry at.
pub(crate) fn first_of(key: &str, batches: &str, layout: Layout) -> Option<u64> {
    let place = key.strip_prefix(batches)?;
    if !place.bytes().all(|b| b.is_ascii_digit() || b == b'/') {
        return None;
    }
    // Twenty nines would be a position past the largest: it does not parse.
    let position: String = place.bytes().filter(|b| *b != b'/').map(|b| (b'9' - b + b'0') as char).collect();
    let first = position.parse().ok()?;
    (layout.place(first) == place).then_some(first)
}

/// Where the offers of the batch with `key` are.
pub(crate) fn offers(stream: &StreamName, id: StreamId, key: &Hash) -> String {
    format!("{stream}/{id}/o/{key}/")
}

/// An offer of the batch with `key` at `first`.
pub(crate) fn offer(stream: &StreamName, id: StreamId, key: &Hash, first: u64) -> String {
    format!("{}{first:0DIGITS$}", offers(stream, id, key))
}

/// The position an offer names.
pub(crate) fn offered_at(key: &str, offers: &str) -> Option<u64> {
    let digits = key.strip_prefix(offers)?;
    if digits.len() != DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// An object that is created once, by one of any number of writers.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Once<'s> {
    /// The record of a stream.
    Record(&'s StreamName),
    /// The batch that starts at a position.
    Batch(&'s StreamName, Laid, u64),
}

impl Once<'_> {
    pub(crate) fn key(&self) -> String {
        match *self {
            Self::Record(stream) => record(stream),
            Self::Batch(stream, of, first) => batch(stream, of, first),
        }
    }

    /// On a share, the `number`-th claim on the object, counted from 0: a
    /// collection that is made once and never taken off. With it a writer
    /// says that it is about to create the object.
    pub(crate) fn claim(&self, number: u32) -> String {
        match *self {
            Self::Record(stream) => format!("{stream}/c/{number}"),
            Self::Batch(stream, of, first) => format!("{stream}/{}/c/{}-{number}", of.id, from_nines(first)),
        }
    }
}

fn from_nines(position: u64) -> String {
    format!("{position:0DIGITS$}").bytes().map(|b| (b'9' - b + b'0') as char).collect()
}

/// A stream's record: which incarnation the name is, in which layout
/// ([`Layout::number`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
#[cbor(map)]
pub(crate) struct Record {
    #[n(0)]
    pub(crate) id: StreamId,
    #[n(1)]
    pub(crate) format: u32,
}

/// A batch as a store keeps it: where it starts, the link before it, and
/// the batch as its writer sent it. As it stands here in [`Layout::Flat`].
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[cbor(map)]
pub(crate) struct Stored {
    #[n(0)]
    pub(crate) first: u64,
    #[n(1)]
    pub(crate) previous: Hash,
    #[n(2)]
    pub(crate) batch: Batch,
}

/// A batch as [`Layout::Folders`] keeps it: its summary first, so that the
/// first bytes tell what a bucket tells in an object's metadata.
#[derive(Encode)]
#[cbor(map)]
struct Headed<'b> {
    #[n(0)]
    summary: Summary,
    #[n(1)]
    previous: Hash,
    #[n(2)]
    batch: &'b Batch,
}

/// [`Headed`], read.
#[derive(Decode)]
#[cbor(map)]
struct ReadHeaded {
    #[n(0)]
    summary: Summary,
    #[n(1)]
    previous: Hash,
    #[n(2)]
    batch: Batch,
}

impl Stored {
    /// The object's body.
    pub(crate) fn encode(&self, layout: Layout) -> Vec<u8> {
        match layout {
            Layout::Flat => wire::encode(self),
            Layout::Folders => {
                wire::encode(&Headed { summary: self.summary(), previous: self.previous, batch: &self.batch })
            }
        }
    }

    /// The batch an object's body holds, or why it holds none.
    pub(crate) fn decode(body: &[u8], layout: Layout) -> Result<Self, String> {
        let (stored, said) = match layout {
            Layout::Flat => (wire::decode::<Self>(body).map_err(|e| e.to_string())?, None),
            Layout::Folders => {
                let ReadHeaded { summary, previous, batch } = wire::decode(body).map_err(|e| e.to_string())?;
                (Self { first: summary.first, previous, batch }, Some(summary))
            }
        };
        if stored.batch.entries.is_empty() {
            return Err("it holds a batch of nothing".into());
        }
        // What is counted on from here on: positions there are.
        if stored.first == 0 || stored.first.checked_add(stored.batch.entries.len() as u64).is_none() {
            return Err(format!("it starts at {}, and a stream has no such positions", stored.first));
        }
        if said.is_some_and(|said| said != stored.summary()) {
            return Err("it says one thing of itself and holds another".into());
        }
        Ok(stored)
    }

    /// The batch's entries from position `from` on, with their positions
    /// and links. The links before `from` are computed, the entries there
    /// not copied.
    pub(crate) fn entries_from(&self, from: u64) -> impl Iterator<Item = Entry> + '_ {
        let epoch = self.batch.epoch;
        let last = self.first + self.batch.entries.len() as u64 - 1;
        self.links().filter(move |(seq, ..)| *seq >= from).map(move |(seq, hash, data)| Entry {
            seq,
            epoch,
            hash,
            data: data.to_vec(),
            ends_batch: seq == last,
        })
    }

    /// Each entry's position and link, with its data.
    pub(crate) fn links(&self) -> impl Iterator<Item = (u64, Hash, &[u8])> + '_ {
        let epoch = self.batch.epoch;
        let mut link = self.previous;
        self.batch.entries.iter().zip(self.first..).map(move |(data, seq)| {
            link = chain::link(&link, seq, epoch, data);
            (seq, link, data.as_slice())
        })
    }

    /// What the object's metadata says of it.
    pub(crate) fn summary(&self) -> Summary {
        let last = self.first + self.batch.entries.len() as u64 - 1;
        let link = self.links().last().map_or(self.previous, |(_, link, _)| link);
        Summary { first: self.first, last, epoch: self.batch.epoch, link, key: self.batch.key() }
    }
}

/// A batch without its entries, as its object's metadata tells it in a
/// bucket, and the start of its body on a share: enough to find the next
/// place, check a cursor at its end, or know it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
#[cbor(map)]
pub(crate) struct Summary {
    #[n(0)]
    pub(crate) first: u64,
    #[n(1)]
    pub(crate) last: u64,
    #[n(2)]
    pub(crate) epoch: Epoch,
    /// The chain link at `last`.
    #[n(3)]
    pub(crate) link: Hash,
    /// The batch's key.
    #[n(4)]
    pub(crate) key: Hash,
}

/// The metadata headers, as S3 takes them on a write and returns them on a
/// read.
const LAST: &str = "x-amz-meta-efema-last";
const EPOCH: &str = "x-amz-meta-efema-epoch";
const LINK: &str = "x-amz-meta-efema-link";
const KEY: &str = "x-amz-meta-efema-key";

impl Summary {
    /// The summary a body in [`Layout::Folders`] starts with, from as much of
    /// the body as there is.
    pub(crate) fn of_start(body: &[u8]) -> Option<Self> {
        let mut decoder = minicbor::Decoder::new(body);
        decoder.map().ok()??;
        (decoder.u32().ok()? == 0).then_some(())?;
        let summary: Self = decoder.decode().ok()?;
        (summary.last >= summary.first).then_some(summary)
    }

    pub(crate) fn headers(&self) -> Vec<(String, String)> {
        vec![
            (LAST.to_string(), self.last.to_string()),
            (EPOCH.to_string(), self.epoch.to_string()),
            (LINK.to_string(), self.link.to_string()),
            (KEY.to_string(), self.key.to_string()),
        ]
    }

    /// The summary of the batch at `first` from its object's headers.
    pub(crate) fn from_headers<'h>(first: u64, header: impl Fn(&str) -> Option<&'h str>) -> Option<Self> {
        let last: u64 = header(LAST)?.parse().ok()?;
        if last < first {
            return None;
        }
        Some(Self {
            first,
            last,
            epoch: Epoch(header(EPOCH)?.parse().ok()?),
            link: header(LINK)?.parse().ok()?,
            key: header(KEY)?.parse().ok()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream() -> StreamName {
        "notes".parse().unwrap()
    }

    fn id() -> StreamId {
        StreamId::from_bytes(*b"0123456789abcdef")
    }

    fn of(layout: Layout) -> Laid {
        Laid { id: id(), layout }
    }

    #[test]
    fn a_listing_starts_from_the_newest_batch() {
        const FIRSTS: [u64; 11] = [1, 2, 9, 10, 11, 99, 100, 12_345, 1_000_000, 987_654_321, u64::MAX];
        for (layout, one) in
            [(Layout::Flat, "/b/99999999999999999998"), (Layout::Folders, "/b/99999999999999/99/99/98")]
        {
            let keys = FIRSTS.map(|first| batch(&stream(), of(layout), first));
            let mut sorted = keys.clone();
            sorted.sort();
            sorted.reverse();
            assert_eq!(sorted, keys, "keys order the other way from positions");
            assert!(keys[0].ends_with(one), "{}", keys[0]);
            let prefix = batches(&stream(), id());
            for (key, first) in keys.iter().zip(FIRSTS) {
                assert_eq!(first_of(key, &prefix, layout), Some(first));
                assert_eq!(key[prefix.len()..].split('/').count(), layout.depth());
            }
        }
    }

    /// What keeps a long stream cheap: a folder never grows past a hundred
    /// names, but for the first, which gains one for a million positions.
    #[test]
    fn no_folder_of_batches_holds_more_than_a_hundred() {
        let mut folders = std::collections::BTreeMap::<String, std::collections::BTreeSet<String>>::new();
        for first in (1..=30_000).chain(2_999_900..=3_000_100) {
            let place = Layout::Folders.place(first);
            let mut at = 0;
            for name in place.split('/') {
                folders.entry(place[..at].to_string()).or_default().insert(name.to_string());
                at += name.len() + 1;
            }
        }
        assert_eq!(folders[""].len(), 3);
        assert!(folders.values().all(|names| names.len() <= 100));
        assert_eq!(folders["99999999999999/99/99/"].len(), 99, "positions 1 to 99");
    }

    #[test]
    fn a_key_that_is_not_a_batch_is_not_read_as_one() {
        let prefix = batches(&stream(), id());
        let flat = |place: &str| first_of(&format!("{prefix}{place}"), &prefix, Layout::Flat);
        let folders = |place: &str| first_of(&format!("{prefix}{place}"), &prefix, Layout::Folders);
        assert_eq!(flat("9999"), None);
        assert_eq!(flat("9999999999999999999x"), None);
        assert_eq!(first_of("other/b/99999999999999999998", &prefix, Layout::Flat), None);
        // Nines for more than the largest position.
        assert_eq!(flat("00000000000000000000"), None);
        // One layout's is not the other's, nor a folder cut elsewhere.
        assert_eq!((flat("99999999999999999998"), folders("99999999999999/99/99/98")), (Some(1), Some(1)));
        assert_eq!((flat("99999999999999/99/99/98"), folders("99999999999999999998")), (None, None));
        assert_eq!((folders("999999999999999/9/99/98"), folders("99999999999999/99/98")), (None, None));
        let key = Hash::from_bytes([7; 32]);
        let offers = offers(&stream(), id(), &key);
        assert_eq!(offered_at(&offer(&stream(), id(), &key, 42), &offers), Some(42));
        assert_eq!(offered_at(&format!("{offers}42"), &offers), None);
    }

    #[test]
    fn a_stored_batch_links_its_entries_from_the_link_before_it() {
        let previous = chain::genesis(&id());
        let stored = Stored {
            first: 1,
            previous,
            batch: Batch { epoch: Epoch(2), entries: vec![b"a".to_vec(), b"bc".to_vec()], stream: None, first: None },
        };
        let entries: Vec<Entry> = stored.entries_from(1).collect();
        assert_eq!(stored.entries_from(2).map(|entry| entry.seq).collect::<Vec<_>>(), [2]);
        let one = chain::link(&previous, 1, Epoch(2), b"a");
        assert_eq!(entries[0], Entry { seq: 1, epoch: Epoch(2), hash: one, data: b"a".to_vec(), ends_batch: false });
        assert_eq!(entries[1].hash, chain::link(&one, 2, Epoch(2), b"bc"));
        assert!(entries[1].ends_batch, "the last entry of a batch does not say it ends it");
        let summary = stored.summary();
        assert_eq!((summary.first, summary.last, summary.epoch, summary.link), (1, 2, Epoch(2), entries[1].hash));
        assert_eq!(summary.key, stored.batch.key());
        let headers = summary.headers();
        let read = Summary::from_headers(1, |name| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str()));
        assert_eq!(read, Some(summary));
        assert_eq!(
            Summary::from_headers(3, |name| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())),
            None
        );
    }

    /// The reference page is the contract for clients in other languages:
    /// what it says the keys, the bodies and the metadata are must be what
    /// this code writes.
    #[test]
    fn the_reference_page_describes_this_layout() {
        let page = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/src/content/docs/reference/bucket.md"
        ))
        .expect("the reference page of the layout");
        let says = |text: &str| assert!(page.contains(text), "the page does not say {text:?}");
        says(&format!("`{PROBE}`"));
        says("| 1 | `format` | uint | the layout: `1` in a bucket, `2` on a share |");
        says(&format!("Position 1 is\n`{}`", from_nines(1)));
        says(&format!("position 10 is `{}`", from_nines(10)));
        says("| `<stream>/stream` |");
        says("| `<stream>/<id>/b/<first, from nines>` |");
        says("| `<stream>/<id>/o/<batch key>/<first>` |");
        says(&format!("| `{}` |", crate::bucket::sign::TOKEN));
        // The share's form.
        says(&format!("holding the object as the file `{BODY}`"));
        says(&format!("makes the collection `{TEMP}/<name>/`"));
        says("| `<stream>/<id>/b/<14 digits>/<2>/<2>/<2>` |");
        says(&format!("Position 1234567 is\n`{}`", Layout::Folders.place(1_234_567)));
        says("| `<stream>/c/<n>/` |");
        says("| `<stream>/<id>/c/<first, from nines>-<n>/` |");
        says("`Overwrite: F`");
        for header in [LAST, EPOCH, LINK, KEY] {
            says(&format!("| `{header}` |"));
        }
        assert_eq!(record(&stream()), "notes/stream");
        assert_eq!(batch(&stream(), of(Layout::Flat), 1), format!("notes/{}/b/99999999999999999998", id()));
        assert_eq!(batch(&stream(), of(Layout::Folders), 1), format!("notes/{}/b/99999999999999/99/99/98", id()));
        let key = Hash::from_bytes([7; 32]);
        assert_eq!(offer(&stream(), id(), &key, 5), format!("notes/{}/o/{key}/00000000000000000005", id()));
        // The bodies' tables, key by key.
        for row in [
            "| 0 | `id` | identity |",
            "| 0 | `summary` | map |",
            "| 1 | `last` | uint |",
            "| 3 | `link` | link |",
            "| 4 | `key` | batch key |",
            "| 0 | `first` | uint |",
            "| 1 | `previous` | link |",
            "| 2 | `batch` | [batch]",
        ] {
            says(row);
        }
    }

    // The layout is a contract between devices, like the wire format: an
    // object written by one release is read by every other. If this test
    // fails, the change is a new layout, not a fix.
    #[test]
    fn what_a_bucket_holds_is_frozen() {
        let record = Record { id: id(), format: 1 };
        let mut expected = vec![0xa2, 0x00, 0x50];
        expected.extend_from_slice(b"0123456789abcdef");
        expected.extend_from_slice(&[0x01, 0x01]);
        assert_eq!(efema_proto::wire::encode(&record), expected);

        let stored = Stored {
            first: 3,
            previous: Hash::from_bytes([0xcd; 32]),
            batch: Batch { epoch: Epoch(1), entries: vec![b"x".to_vec()], stream: None, first: None },
        };
        let mut expected = vec![0xa3, 0x00, 0x03, 0x01, 0x58, 0x20];
        expected.extend_from_slice(&[0xcd; 32]);
        expected.extend_from_slice(&[0x02, 0xa2, 0x00, 0x01, 0x01, 0x81, 0x41, b'x']);
        assert_eq!(efema_proto::wire::encode(&stored), expected);
        assert_eq!(Stored::decode(&expected, Layout::Flat).unwrap(), stored);

        // On a share: the summary, then the same two.
        let summary = stored.summary();
        let mut headed = vec![0xa3, 0x00, 0xa5, 0x00, 0x03, 0x01, 0x03, 0x02, 0x01, 0x03, 0x58, 0x20];
        headed.extend_from_slice(summary.link.as_bytes());
        headed.extend_from_slice(&[0x04, 0x58, 0x20]);
        headed.extend_from_slice(summary.key.as_bytes());
        headed.extend_from_slice(&expected[3..]);
        assert_eq!(stored.encode(Layout::Folders), headed);
        assert_eq!(Stored::decode(&headed, Layout::Folders).unwrap(), stored);
    }

    /// A share's batch tells its summary from its start, and is not believed
    /// when it holds something else.
    #[test]
    fn a_batch_on_a_share_starts_with_its_summary() {
        let stored = Stored {
            first: 7,
            previous: Hash::from_bytes([0xcd; 32]),
            batch: Batch { epoch: Epoch(300), entries: vec![vec![1; 70_000], vec![2; 9]], stream: None, first: None },
        };
        let body = stored.encode(Layout::Folders);
        let summary = Summary::of_start(&body[..200]).expect("two hundred bytes are enough");
        assert_eq!(summary, stored.summary());
        assert_eq!((summary.first, summary.last, summary.epoch), (7, 8, Epoch(300)));
        assert_eq!(Summary::of_start(&body[..40]), None);
        assert_eq!(Summary::of_start(&stored.encode(Layout::Flat)), None, "another layout's");
        assert!(Stored::decode(&stored.encode(Layout::Flat), Layout::Folders).is_err());
        assert!(Stored::decode(&body, Layout::Flat).is_err());

        let mut other = body.clone();
        *other.last_mut().unwrap() ^= 1;
        let refused = Stored::decode(&other, Layout::Folders).unwrap_err();
        assert!(refused.contains("says one thing"), "{refused}");
        let nothing = Stored { batch: Batch { entries: Vec::new(), ..stored.batch.clone() }, ..stored.clone() };
        for layout in [Layout::Flat, Layout::Folders] {
            // Its links are not looked at: there may be no such positions.
            for first in [0, u64::MAX] {
                let nowhere = Stored { first, ..stored.clone() };
                let summary = Summary { first, ..summary };
                let body = match layout {
                    Layout::Flat => wire::encode(&nowhere),
                    Layout::Folders => {
                        wire::encode(&Headed { summary, previous: nowhere.previous, batch: &nowhere.batch })
                    }
                };
                assert!(Stored::decode(&body, layout).unwrap_err().contains("no such positions"), "{layout:?} {first}");
            }
        }
        assert!(Stored::decode(&wire::encode(&nothing), Layout::Flat).unwrap_err().contains("nothing"));
    }
}
