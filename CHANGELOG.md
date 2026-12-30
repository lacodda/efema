# Changelog

All notable changes to efema are documented here, generated from the commit
history by [git-cliff](https://git-cliff.org).

What a device writes is a contract of five parts, each with a version of its
own: the protocol (1, paths under `/v1`), the sealed blob and the lock (1),
the entry (2), the key entry (1) and a stream's layout, in a bucket (1) or on
a WebDAV share (2, and 1 for a stream begun before 0.15) - see
https://lacodda.github.io/efema/reference/format/. A change to any of them is
a new version of that part, with a "Breaking Changes" section here and the way
across, or a plain statement that there is none. The relay's database and the
client's state file carry schema versions of their own, checked before
reading, and each release carries an older one forward.

`lacodda-seal` and `lacodda-tear` keep versions of their own (lacodda-seal
0.1.0 since efema 0.2.0, lacodda-tear 0.1.0 since efema 0.4.0 and 0.1.1 since 0.6.0); their changes
are listed under the efema release they shipped with.

A release is added with:

```console
$ git cliff --unreleased --tag vX.Y.Z --prepend CHANGELOG.md
```

## [0.15.0] - 2026-12-30

### Breaking Changes

- **A stream begun on a share lies in layout 2**: a stream begun on a WebDAV share by this release is kept
in folders, layout 2 of the format, and a device with an older release
does not read it: it says that the app needs an update. Update every
device before one of them begins a new stream on a share. A stream begun
by an older release goes on in layout 1, and nothing has to be moved. On
Nextcloud and ownCloud, where two devices could take one place in the
order, only this release writes safely. A relay moves its database to
schema 5 on its first start, and an older one no longer opens it.

### Features

- Do not use a connection from before a sleep
- Remove a stream
- Invite a device with one line of text
- Keep a long stream on a share cheap to open
- Say whether an error can pass by waiting

### Bug Fixes

- Unpack with the system's tar on Windows
- Start a stream with credentials held to a prefix
- Let one writer at a time take a place on a share
- Let go of a share's connection before the server does
- Keep what is said to this machine on it
- Read a share that refuses every write
- Tell a refusal from no answer in the doctor's report
- Stop when a stream is gone, pause when a sync fails
- Advise starting over only where the stream is gone
- Say that an empty object is empty
- Wait twenty seconds for a name another request holds

### Documentation

- Show the relay's start and the server upgrade to 0.14.0 as they printed
- Show the android module on docs.rs
- Say which address of a bucket to take, and what 0.14 could not do
- What a long stream on a share costs, and why it lies in folders
- The status at 0.15, and what a start costs on a slow server
- Rclone's S3 refuses an empty object, and is no place for a stream
- Compare the two layouts where a request is slow
- A stream begun on a share lies in layout 2

### Testing

- An invitation with a letter too many is damaged
- The invitation's page is not a command's
- Wait for a kept connection, and run no relay on a phone
- Fail where a share's test would hang, and time the wake itself
- A new folder that a proxy asked for twice

### Build

- Update the dependencies

### CI

- Run macOS daily and before a release, not on every push
- Check shares against Nextcloud and ownCloud as well
- Check a bucket at both forms of its address
- Say why without naming a release

## [0.14.0] - 2026-12-10

### Features

- Ask Android whether to trust a relay over HTTPS

### Bug Fixes

- Read a listing again when it shows a temporary name
- Open the state on Android when built with an older Rust
- Move off the yanked serde_core 1.0.229

### Documentation

- Show the relay's start and the server upgrade to 0.13.0 as they printed
- Add the phone guide and ADR 0026

### CI

- Run the client on Android and iOS

## [0.13.0] - 2026-12-02

### Bug Fixes

- Move off the yanked pin-project-lite 0.2.18
- Read before taking a refused probe for read-only credentials
- Take a token refused as an invalid request for a refused one
- Read a listing again when it catches an object half made

### Documentation

- Show the relay's start and the server upgrade to 0.12.0 as they printed
- List the S3 services checked and how they differ

### CI

- Find the release run by its commit without the API's filter
- Run the bucket tests against five S3 services

## [0.12.0] - 2026-12-02

### Features

- Keep a stream on a WebDAV share
- Sync and copy through a WebDAV share

### Documentation

- Show the server upgrade to 0.11.0 as it printed
- Add the WebDAV share guide and ADR 0024
- Name the share in the layout part of the format

## [0.11.0] - 2026-11-24

### Features

- Read a session token from AWS_SESSION_TOKEN
- Take temporary credentials from a provider

### Documentation

- Show the relay's start and the server upgrade to 0.10.0 as they printed

### Standard

- Take the line's standard 2026.11.6

## [0.10.0] - 2026-11-11

### Breaking Changes

- **Name the installers' variables after the program**: the installers refuse EFEMA_VERSION and
EFEMA_INSTALL_DIR and name the variable to set instead - a script
written for them stops rather than installing where it was not told.

### Features

- Name the installers' variables after the program

### Bug Fixes

- Upgrade a relay on Windows while it runs
- Name the version asked for when it is no tag

### Documentation

- Show the server upgrade to 0.9.0 as it printed
- Install the relay with Homebrew and Scoop

### Build

- Describe a release of efema in release.toml

### CI

- End the release notes with what was checked live
- Publish to crates.io only once the release is out
- Install into a scratch directory and over a running relay

### Standard

- Take the line's standard 2026.11.5

## [0.9.0] - 2026-10-31

### Breaking Changes

- **A batch says where it goes, a page where batches end**: wire::Batch has a `first` field and wire::Entry an
`ends_batch` one, so a literal of either names them. A relay database
moves to schema 4 on its first start, and an older release no longer
opens it.

### Features

- A batch says where it goes, a page where batches end
- Keep a bucket's streams under a prefix
- Copy a stream to another relay or bucket, in place

### Documentation

- Show the server upgrade to 0.8.0 as it printed

### Testing

- Check a target ahead of the stream where the stream ends
- A copy stops at the first batch an old target misplaces

## [0.8.0] - 2026-10-30

### Breaking Changes

- **Name the part of the format a reader meets too new**: `Error::NewerEntryFormat` and `Error::NewerCodec` are
replaced by `Error::NewerFormat { stream, seq, part, version }`, with
`seq` an `Option` - none for a bucket's layout.

### Features

- Name the part of the format a reader meets too new

### Documentation

- Show the server install and upgrade of 0.7.0 as they printed
- Write the format down as a contract, with vectors to check it
- Say what to do when something goes wrong
- Keep efema's own header, naming the format's parts

### Standard

- Take the line's standard 2026.11.1
- Ask setup-node for the newest Node in the docs jobs

## [0.7.0] - 2026-10-23

### Features

- Sync through an S3 bucket, with no server of one's own
- Sync a folder through an S3 bucket, and time the first sync there

### Bug Fixes

- Look for a batch sent again after the head, every round
- Take ctutils, rustls-webpki and webpki-root-certs past three advisories

### Refactoring

- Let the metadata check say where a batch starts

### Documentation

- Show the server install and upgrade as the stand printed them
- Keep a stream in a bucket by creating only what is not there
- Sync without a server, through an S3 bucket
- Say the status in three lines

### Testing

- Race the creation of a stream, and tamper with what a bucket says
- Credentials that only read pull and keep nothing to send

### CI

- Test the bucket against MinIO, and time the first sync through it

### Standard

- Take the line's standard 2026.11

## [0.6.0] - 2026-10-19

### Features

- Pass bytes slowly, as on a network that keeps moving
- Give up on a connection gone silent, never on a slow one
- Time the first sync of a vault, up and down
- Install the relay with one command, and run it as a service on Linux

### Bug Fixes

- Leave out a file larger than the relay takes, not the whole folder
- Ask git from inside the repository, not by its path

### Documentation

- Hold a request to progress, not to a clock
- Install with one command, and run the relay on a server

### Testing

- Hold a long wait apart from a stall, and bound the stall test


## [0.5.0] - 2026-10-15

### Breaking Changes

- **Reach a relay only with an access key, within its limits**: every request under /v1 carries an access key, and
the client's Relay::new takes one with the address. Relay::open takes
a Config. The relay's commands name a stream as space/name. The
client's Limits is the record the relay announces.

### Features

- Reach a relay only with an access key, within its limits

### Bug Fixes

- Take the entry limit down with a lowered body
- Take rustls 0.23.46 past four advisories

### Testing

- Hold a key's access and the kept limits to the relay's
- Hold plain http to this machine in a unit test


## [0.4.0] - 2026-10-11

### Breaking Changes

- **Know a batch by what it holds, and write it once**: equal batches are one batch: the same bytes written
twice to a stream land once. `Store::append` takes a `Batch`.
- **Keep what is pushed on the device until the relay has it**: push returns `Sent` instead of `Pushed` with
positions; `Error::Interrupted` is replaced by `Error::Unsent`, which
also wraps any reason sending stopped after the items were kept.

### Features

- Add lacodda-tear, a proxy that tears connections for tests
- Know a batch by what it holds, and write it once
- Keep what is pushed on the device until the relay has it

### Bug Fixes

- Send each queued batch at most once per send

### Testing

- Show what an older app left waiting refused until forgotten
- Hold the queue to answers that do not fit and to an outage


## [0.3.0] - 2026-10-09

### Breaking Changes

- **Compress entries and change passphrases without resealing**: key entries carry the key's seal, and entries are
written in format 2; streams written by 0.2 are not read.

### Features

- Compress entries and change passphrases without resealing

### Testing

- Show that the relay keeps and logs nothing readable
- Start an empty relay rather than delete a directory Windows holds


## [0.2.0] - 2026-10-09

### Features

- Let a batch name the stream it is meant for
- Add lacodda-seal, the line's sealing
- Add the efema client library, sealed from its first release
- Add mini-vault, a folder synced through the relay

### Documentation

- Document sealing, the client and the example app

### Testing

- Hold the sealing page and the four crates to the code
- Refuse an entry no client wrote rather than skip it
- Check the sealing page from the client's own tests

### CI

- Publish each crate at its own version, in dependency order


## [0.1.0] - 2026-10-08

### Features

- Define the wire format of protocol version 1
- Keep streams in SQLite and serve them over HTTP

### Documentation

- Add the documentation site, the decisions and the README

### Testing

- Hold the published face of the project to the code

### Build

- Lay out the repository on the line's standard

### CI

- Ask for a crates.io token only when there is something to publish



