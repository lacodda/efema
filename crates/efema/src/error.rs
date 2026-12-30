//! What can go wrong, by what the app should do about it.

use std::path::PathBuf;

use efema_proto::wire::ProblemCode;
use efema_proto::{Epoch, StreamName};
use lacodda_seal::KeyId;

use crate::transport::TransportError;

/// Why a client operation failed.
///
/// The variants are sorted by what the app can do: try again later
/// ([`Error::Transport`], [`Error::Unsent`]), update itself ([`Error::EpochBehind`],
/// [`Error::NewerEpoch`], [`Error::NewerFormat`]),
/// ask the person ([`Error::WrongPassphrase`], [`Error::KeyMismatch`],
/// [`Error::PassphraseRace`]) or the relay's operator ([`Error::Unauthorized`],
/// [`Error::ReadOnly`], [`Error::QuotaExceeded`]), or recover a stream
/// the relay no longer has as this device knew it ([`Error::StreamGone`],
/// [`Error::StreamReplaced`], [`Error::CursorAhead`],
/// [`Error::CursorDiverged`]).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The relay could not be reached, refused for a reason not listed below,
    /// or answered something that is not the protocol. Usually worth trying
    /// again later - after the time a `rate_limited` refusal names.
    #[error(transparent)]
    Transport(TransportError),

    /// The relay does not take the access key: it was revoked, or never
    /// handed out there - or, for a bucket, its credentials ran out and
    /// nothing handed out the next ones. The person needs a key from the
    /// relay's operator.
    #[error("{relay} does not take the access key: it was revoked, it ran out, or it was never handed out there")]
    Unauthorized { relay: String },
    /// The access this device has - a relay's key, a bucket's credentials, a
    /// share's login - reads the stream and does not write to it.
    /// Nothing was kept to be sent: a device with such a key only reads.
    #[error("this device reads stream {stream} and does not write to it: its access is for reading")]
    ReadOnly { stream: StreamName },
    /// The stream's space on the relay holds all it may: the relay takes
    /// nothing more until its operator gives the space more room. What was
    /// pushed waits on the device.
    #[error("the relay's space for stream {stream} is full: it may hold {quota} bytes")]
    QuotaExceeded { stream: StreamName, quota: u64 },

    /// The stream this device synced with is not on the relay any more - its
    /// operator removed it, or its data was lost. Nothing was written: a
    /// client never creates a stream it already knew under a name.
    #[error("stream {stream} is gone from the relay")]
    StreamGone { stream: StreamName },
    /// The name now belongs to another incarnation of the stream - the relay
    /// was wiped and the stream written again. Nothing was written.
    #[error("stream {stream} on the relay is not the one this device synced with")]
    StreamReplaced { stream: StreamName },
    /// The relay has fewer entries than this device has read: it lost recent
    /// entries, typically to a restore from an older backup.
    #[error("stream {stream} ends at {head} on the relay, and this device has read up to {cursor}")]
    CursorAhead { stream: StreamName, cursor: u64, head: u64 },
    /// The relay's history at this device's cursor is not the one the device
    /// read - it went another way since.
    #[error("stream {stream} on the relay has another history at position {seq} than the one this device read")]
    CursorDiverged { stream: StreamName, seq: u64 },
    /// An entry's link does not follow from the one before: the relay sent a
    /// history that does not hold together.
    #[error("stream {stream}: the entry at position {seq} does not follow from the one before it")]
    BrokenChain { stream: StreamName, seq: u64 },

    /// A newer version of the app has moved the stream to a newer epoch; this
    /// one can no longer write to it. The app needs updating. `ours` is the
    /// epoch of what was being sent - for items an older version of the app
    /// left waiting, older than the app's own.
    #[error(
        "stream {stream} is at epoch {current}, and this app writes epoch {ours}: a newer version of the app has written to it"
    )]
    EpochBehind { stream: StreamName, ours: Epoch, current: Epoch },
    /// The next entry was written in a newer epoch than this app reads. The
    /// cursor stays before it; the app needs updating to read on.
    #[error("stream {stream}: the entry at position {seq} is in epoch {entry}, and this app reads up to epoch {ours}")]
    NewerEpoch { stream: StreamName, seq: u64, ours: Epoch, entry: Epoch },
    /// A newer release of this library wrote part of the stream in a
    /// version of the format this one does not read: `part` says which part,
    /// `version` which version. `seq` is the entry's position - none for the
    /// stream's layout in a bucket, which is the whole stream's. Nothing past
    /// it is read, and the cursor stays before it; the app needs updating.
    #[error("{}", newer_format(stream, *seq, *part, *version))]
    NewerFormat { stream: StreamName, seq: Option<u64>, part: Part, version: u32 },

    /// The passphrase does not unlock the stream's key. When the passphrase
    /// was changed on another device, the old one stops opening the stream
    /// here once this device has read the change.
    #[error("the passphrase does not unlock the key of stream {stream}")]
    WrongPassphrase { stream: StreamName },
    /// Another device changed the passphrase at the same moment, and its
    /// change came first in the stream: the passphrase is now the one it set.
    #[error(
        "the passphrase of stream {stream} was changed on another device at the same moment, and that change holds"
    )]
    PassphraseRace { stream: StreamName },
    /// The key given is not the stream's key.
    #[error("stream {stream} is sealed under key {stream_key}, not under the key given ({ours})")]
    KeyMismatch { stream: StreamName, ours: KeyId, stream_key: KeyId },
    /// A key was given for a stream that has no key yet. A stream's key is
    /// created with a passphrase, so that every device can unlock it.
    #[error("stream {stream} has no key yet: open it with a passphrase the first time")]
    NoStreamKey { stream: StreamName },
    /// An entry is sealed under a key this device does not have.
    #[error("stream {stream}: the entry at position {seq} is sealed under key {key}, which this device does not have")]
    UnknownKey { stream: StreamName, seq: u64, key: KeyId },
    /// An entry does not open under the stream's key: it was changed after
    /// sealing. A relay can withhold entries but not alter them, and this is
    /// that refusal.
    #[error("stream {stream}: the entry at position {seq} does not open - it was changed after it was sealed")]
    Inauthentic { stream: StreamName, seq: u64 },
    /// An entry that no efema client wrote: neither a sealed entry nor a key.
    #[error("stream {stream}: the entry at position {seq} was not written by an efema client")]
    ForeignEntry { stream: StreamName, seq: u64 },
    /// Sealing or a key failed for a reason of its own.
    #[error(transparent)]
    Seal(#[from] lacodda_seal::Error),

    /// One item is larger than the relay takes. Before a push keeps it,
    /// `size` and `limit` are the item's; for an item already waiting, which
    /// the relay's limits came down below, they are the sealed entry's.
    #[error("an item of {size} bytes is larger than the {limit} bytes the relay takes")]
    ItemTooLarge { size: usize, limit: usize },
    /// Sending stopped with items still waiting on this device: they are
    /// kept, sealed, and go with the next [`Client::push`](crate::Client::push)
    /// or [`Client::send`](crate::Client::send). The source says why it
    /// stopped - a [`Error::Transport`] is worth trying again later; an
    /// [`Error::EpochBehind`], [`Error::StreamGone`] or
    /// [`Error::StreamReplaced`] will not pass by waiting.
    #[error("{unsent} items wait on this device to be sent")]
    Unsent {
        unsent: usize,
        #[source]
        source: Box<Error>,
    },

    /// The state file could not be read or written.
    #[error("the sync state in {path} failed")]
    State {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    /// The state file belongs to a newer release of this library.
    #[error("the sync state in {path} has schema version {found}, newer than this library reads")]
    StateNewer { path: PathBuf, found: i64 },
    /// Another process has the state file open.
    #[error("the sync state in {0} is in use by another process")]
    StateBusy(PathBuf),
    /// The state file's lock could not be taken.
    #[error("cannot lock the sync state {path}")]
    StateLock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The operating system's random source failed.
    #[error("the operating system's random source failed")]
    Random,
}

impl Error {
    /// Whether it can pass by waiting: the same call may succeed later with
    /// nothing changed on this device - the network is back, the relay has
    /// started again, its operator gave the space more room.
    ///
    /// An app that syncs in the background tries again after a pause while
    /// this is so, and stops and says what happened when it is not. The pause
    /// is the app's: a [`Client::wait`](crate::Client::wait) returns at once
    /// when the stream has moved, and a stream that is gone, or that a newer
    /// app writes, has moved however often it is asked for.
    ///
    /// A refusal this release does not know counts as one that passes.
    pub fn is_temporary(&self) -> bool {
        match self {
            Self::Transport(e) => e.is_temporary(),
            Self::Unsent { source, .. } => source.is_temporary(),
            Self::QuotaExceeded { .. } | Self::StateBusy(_) => true,
            Self::Unauthorized { .. }
            | Self::ReadOnly { .. }
            | Self::StreamGone { .. }
            | Self::StreamReplaced { .. }
            | Self::CursorAhead { .. }
            | Self::CursorDiverged { .. }
            | Self::BrokenChain { .. }
            | Self::EpochBehind { .. }
            | Self::NewerEpoch { .. }
            | Self::NewerFormat { .. }
            | Self::WrongPassphrase { .. }
            | Self::PassphraseRace { .. }
            | Self::KeyMismatch { .. }
            | Self::NoStreamKey { .. }
            | Self::UnknownKey { .. }
            | Self::Inauthentic { .. }
            | Self::ForeignEntry { .. }
            | Self::Seal(_)
            | Self::ItemTooLarge { .. }
            | Self::State { .. }
            | Self::StateNewer { .. }
            | Self::StateLock { .. }
            | Self::Random => false,
        }
    }
}

/// A part of the format, each with a version of its own - what
/// [`Error::NewerFormat`] names. The
/// [format page](https://lacodda.github.io/efema/reference/format/) says
/// where each one carries its version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Part {
    /// How a stream is kept in a bucket: the `format` of its record.
    Layout,
    /// A sealed blob of `lacodda-seal`: its second byte.
    Seal,
    /// A lock of a stream's key, of `lacodda-seal`: its second byte.
    Lock,
    /// What a sealed entry holds: its first byte inside the seal.
    Entry,
    /// How an entry holds its item: the codec byte.
    Codec,
}

impl std::fmt::Display for Part {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Layout => "layout",
            Self::Seal => "seal format",
            Self::Lock => "lock format",
            Self::Entry => "entry format",
            Self::Codec => "codec",
        })
    }
}

fn newer_format(stream: &StreamName, seq: Option<u64>, part: Part, version: u32) -> String {
    match seq {
        Some(seq) => {
            format!(
                "stream {stream}: the entry at position {seq} is in {part} {version}, newer than this library reads"
            )
        }
        None => format!("stream {stream} is in {part} {version}, newer than this library reads"),
    }
}

impl From<TransportError> for Error {
    /// A refusal that means the same wherever it comes from has a variant of
    /// its own; the rest stay what the transport said.
    fn from(e: TransportError) -> Self {
        match &e {
            TransportError::Refused { at, problem } if problem.code == ProblemCode::Unauthorized => {
                Self::Unauthorized { relay: at.clone() }
            }
            TransportError::NewerFormat { stream, part, version, .. } => {
                Self::NewerFormat { stream: stream.clone(), seq: None, part: *part, version: *version }
            }
            _ => Self::Transport(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use efema_proto::wire::Problem;

    use super::*;

    fn refused(code: ProblemCode) -> Error {
        let message = "for a reason".to_string();
        let problem = Problem { code, message, head: None, epoch: None, limit: None, retry: None };
        TransportError::Refused { at: "relay".into(), problem: Box::new(problem) }.into()
    }

    #[test]
    fn what_passes_by_waiting_is_told_from_what_does_not() {
        let at = || "relay".to_string();
        let stream: StreamName = "notes".parse().unwrap();
        let unsent = |source| Error::Unsent { unsent: 1, source: Box::new(source) };
        for passes in [
            TransportError::Unreachable { at: at(), source: "refused".into() }.into(),
            TransportError::Stalled { at: at(), quiet: crate::STALL }.into(),
            TransportError::Credentials { at: at(), source: "no network".into() }.into(),
            TransportError::NotProtocol { at: at(), reason: "a proxy's page".into() }.into(),
            refused(ProblemCode::RateLimited),
            refused(ProblemCode::Internal),
            refused(ProblemCode::OutOfPlace),
            refused(ProblemCode::Other("of a later release".into())),
            Error::QuotaExceeded { stream: stream.clone(), quota: 1 },
            unsent(refused(ProblemCode::RateLimited)),
        ] {
            assert!(passes.is_temporary(), "{passes:?}");
        }
        let gone = || Error::StreamGone { stream: stream.clone() };
        let newer = TransportError::NewerFormat { at: at(), stream: stream.clone(), part: Part::Layout, version: 9 };
        for stays in [
            refused(ProblemCode::Unauthorized),
            refused(ProblemCode::Forbidden),
            refused(ProblemCode::HttpsRequired),
            refused(ProblemCode::NotFound),
            refused(ProblemCode::TooLarge),
            newer.into(),
            gone(),
            unsent(gone()),
            Error::NewerEpoch { stream: stream.clone(), seq: 2, ours: Epoch(1), entry: Epoch(2) },
            Error::ReadOnly { stream: stream.clone() },
        ] {
            assert!(!stays.is_temporary(), "{stays:?}");
        }
    }
}
