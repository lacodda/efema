# Architecture decisions

One file per decision, numbered, newest last. A decision that replaces an
earlier one says so; the earlier one is marked superseded rather than deleted.

| # | Decision | Status |
| --- | --- | --- |
| [0001](0001-record-architecture-decisions.md) | Record architecture decisions | Accepted |
| [0002](0002-dependabot-is-off.md) | Dependabot is off on purpose | Accepted |
| [0003](0003-three-crates.md) | Three crates - the wire format, the relay, the client | Accepted |
| [0004](0004-positions-a-chain-and-an-identity.md) | Positions, a hash chain and an identity per stream | Accepted |
| [0005](0005-cbor-over-http.md) | CBOR over HTTP/1.1, versioned by path | Accepted |
| [0006](0006-sqlite-with-invariants-in-the-schema.md) | SQLite, with the invariants in the schema | Accepted |
| [0007](0007-waiting-is-a-long-poll.md) | Waiting is a long poll that carries positions only | Accepted |
| [0008](0008-lacodda-seal-in-this-workspace.md) | lacodda-seal lives here, with a version of its own | Accepted |
| [0009](0009-a-stream-key-locked-in-the-stream.md) | One random key per stream, locked under the passphrase, kept in the stream | Accepted |
| [0010](0010-the-client-library.md) | The client - async, at least once, and a writer names its stream | Accepted |
| [0011](0011-compressed-before-sealed.md) | Items are compressed before they are sealed, with a codec byte of their own | Accepted |
| [0012](0012-a-changed-passphrase-is-a-new-lock.md) | A changed passphrase is a new lock of the same key, sealed by the key | Accepted |
| [0013](0013-a-batch-is-known-by-what-it-holds.md) | A batch is known by what it holds, and written once | Accepted |
| [0014](0014-what-is-pushed-waits-on-the-device-sealed.md) | What is pushed waits on the device, sealed and cut, until the relay has it | Accepted |
| [0015](0015-lacodda-tear-in-this-workspace.md) | lacodda-tear - torn connections for tests - lives here, with a version of its own | Accepted |
| [0016](0016-an-access-key-opens-a-space.md) | An access key opens a space; a key reads, or reads and writes | Accepted |
| [0017](0017-limits-are-announced-and-a-refused-queue-is-cut-again.md) | Limits are the operator's, announced per key; a queue refused as too large is cut again | Accepted |
| [0018](0018-the-relay-answers-only-through-the-door.md) | The relay answers its own machine and HTTPS through the door, and nothing else | Accepted |
| [0019](0019-a-request-is-held-to-progress-not-a-clock.md) | A request is held to progress, not to a clock | Accepted |
| [0020](0020-a-stream-in-a-bucket.md) | A stream in a bucket, kept in order by creating only what is not there | Accepted |
| [0021](0021-the-format-is-a-contract-of-versioned-parts.md) | The format is a contract of parts, each with a version, held by vectors two implementations write | Accepted |
| [0022](0022-a-stream-is-copied-batch-by-batch-in-place.md) | A stream is copied batch by batch, each batch in its place, through the protocol | Accepted |
| [0023](0023-a-bucket-asks-a-provider-for-its-credentials.md) | A bucket asks a provider for its credentials: before they run out, and when they are refused | Accepted |
| [0024](0024-a-stream-on-a-webdav-share.md) | A stream on a WebDAV share, kept in order by moving a filled folder onto a free name | Accepted |
| [0025](0025-a-bucket-is-checked-against-five-services-with-no-setting-per-service.md) | A bucket is checked against five services, and their differences are taken one way, with no setting per service | Accepted |
| [0026](0026-on-android-the-device-vouches-for-the-relay.md) | On Android the device vouches for the relay, and the app introduces itself to it first | Accepted |
| [0027](0027-a-connection-does-not-outlive-sleep.md) | A connection does not outlive sleep, and silence is counted through it | Accepted |
| [0028](0028-a-stream-is-removed-whole-by-the-operator.md) | A stream is removed whole, by the operator | Accepted |
| [0029](0029-an-invitation-is-one-line-and-a-part-of-the-format.md) | An invitation is one line of text, and a part of the format | Accepted |
| [0030](0030-one-writer-at-a-time-on-a-share.md) | One writer at a time takes a place on a share | Accepted |
| [0031](0031-a-long-stream-on-a-share-is-kept-in-folders.md) | A long stream on a share is kept in folders, and a batch starts with its summary | Accepted |
