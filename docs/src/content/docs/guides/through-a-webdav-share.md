---
title: Through a WebDAV share
description: Sync through a folder on a WebDAV share - a NAS, a hosted drive, an Apache of your own - with nothing to run, what the share has to do for the order to hold, and what it costs.
---

A WebDAV share is a folder on a disk someone else runs - a NAS at home, a
hosted drive, an Apache with `mod_dav` - reached over HTTPS with a login.
Like a [bucket](/efema/guides/without-a-server/), it can stand where the
relay stands: the devices keep the stream in the folder themselves, with the
same seal, the same one order for everyone, the same cursors and the same
exactly-once writing as through a relay.

WebDAV has no write that creates a file only if nothing is there and that
two writers can never both win. Apache - the server under many a NAS and
hosted drive - takes the header that asks for one (`If-None-Match: *`) and
lets two uploads that start together both succeed: tried with sixteen at
once, it let eleven through. What a share does in one step is move a folder
onto a name nobody holds (`MOVE` with `Overwrite: F`) - the file system's own
rename. So efema fills each batch in a folder of its own, where nothing
reads, and moves it into place whole: two devices can never put two batches
in one place. [A stream in a bucket or on a share](/efema/reference/bucket/#on-a-webdav-share)
has the layout, and [ADR 0024](https://github.com/lacodda/efema/blob/main/docs/adr/0024-a-stream-on-a-webdav-share.md)
why it is built this way.

## What the share needs

- **To refuse a move onto a name that is taken**, even when two moves meet.
  A share on a file system does: its rename never puts a folder where one
  with something in it stands. efema's tests run on every change against
  two servers written apart - Apache's `mod_dav` and `rclone serve webdav`.
  Before it writes anything, efema moves a folder onto `.efema-probe` twice,
  and writes nothing to a share that lets the second move through. A server
  that checks the name and moves later, without a lock between the two,
  would pass that check and fail under a race: a share of another kind -
  one that keeps its files in a database, or in a bucket of its own - is
  best tried with the tests in
  [`tests/webdav.rs`](https://github.com/lacodda/efema/blob/main/crates/efema/tests/webdav.rs)
  before a stream lives on it.
- **To show a write to every read after it**, listings included.
- **A folder for the app's streams.** It is made with the first write if the
  folder it goes in is there; deeper than that, the address is more likely a
  mistake than a wish, and nothing is made.

The login is a user and a password, sent with every request in HTTP Basic
authentication - so `https://`, or plain `http://` to this machine only, as
for a relay. Where the share hands out app passwords - a password for one
app, revoked on its own - give efema one of those, not the account's.

## Open a stream

`WebDav` takes the place of `Relay`, and everything else is the same:

```rust
use efema::{Client, Epoch, Secret, State, WebDav};

let state = State::open(data_dir.join("sync.sqlite3"))?;
let share = WebDav::new("https://nas.home.arpa/dav/notes", "me", &app_password)?;
let notes = Client::open(
    share,
    &state,
    "notes".parse()?,
    Epoch(1),
    Secret::Passphrase(passphrase.as_bytes()),
)
.await?;
```

The address is the folder's, as the share gives it - with whatever path its
server puts before the folders. Everything efema keeps is under it.

[Syncing an app](/efema/guides/syncing-an-app/) goes on from here - push,
pull, acknowledge, wait, doctor - word for word.

## A folder, through a share

`mini-vault`, the [example app](/efema/guides/a-synced-folder/), syncs
through a share with `--dav` and `--dav-user`, and reads the password from
`MINI_VAULT_DAV_PASSWORD`:

```console
$ export MINI_VAULT_DAV_PASSWORD='an app password'
$ export MINI_VAULT_PASSPHRASE='several random words, not these'
$ mini-vault --dav http://127.0.0.1:28080/notes --dav-user efema-test --folder ./laptop --state ./laptop-state sync --once
applied 0 change(s), sent 3
$ mini-vault --dav http://127.0.0.1:28080/notes --dav-user efema-test --folder ./desktop --state ./desktop-state sync --once
applied 3 change(s), sent 0
$ mini-vault --dav http://127.0.0.1:28080/notes --dav-user efema-test --folder ./desktop --state ./desktop-state sync --once
applied 0 change(s), sent 1
$ mini-vault --dav http://127.0.0.1:28080/notes --dav-user efema-test --folder ./laptop --state ./laptop-state sync --once
applied 0 change(s), sent 3
conflict: both versions kept, the other one as notes/plan (conflict c5e4d6b3).md
$ mini-vault --dav http://127.0.0.1:28080/notes --dav-user efema-test --folder ./laptop --state ./laptop-state doctor
relay    http://127.0.0.1:28080/notes - answered in 16 ms
access   reads and writes - no quota
stream   vault - stream 2cd0f9f1, epoch 1, 8 entries
cursor   at 5 - 3 entries to read
queue    empty
key      e2090e63b283dcc8 - locked 2026-12-02 (today), argon2id 64 MiB × 3 × 4
device   cde0fbef
epoch    1 - written, and read up to
```

The same run as [through a relay](/efema/guides/a-synced-folder/), the same
merge. What the share holds after it, on the server's disk - the probe, the
stream's record, four batches each in a folder of its own, and the empty
offers made before each of them, none of it readable:

```console
$ find notes -type f -printf '%6s %P\n'
   140 .efema-probe/body
   502 vault/2cd0f9f1bffe35bb0e52bfbafc4ec4dd/b/99999999999999999993/body
   223 vault/2cd0f9f1bffe35bb0e52bfbafc4ec4dd/b/99999999999999999994/body
   349 vault/2cd0f9f1bffe35bb0e52bfbafc4ec4dd/b/99999999999999999997/body
   218 vault/2cd0f9f1bffe35bb0e52bfbafc4ec4dd/b/99999999999999999998/body
     0 vault/2cd0f9f1bffe35bb0e52bfbafc4ec4dd/o/01cfd9211375ada9242d294e4847472c1ed7a49a372271f3ed35369e2fc15341/00000000000000000001
     0 vault/2cd0f9f1bffe35bb0e52bfbafc4ec4dd/o/2ec55722b1ca0085d39aef137879cd0b55839a2a3219e9eb2be862986b8080e9/00000000000000000002
     0 vault/2cd0f9f1bffe35bb0e52bfbafc4ec4dd/o/4e1cbf47dd05a42faab271d20cad51d6b4a40c69a864d6fb44bab6e2bbafbee9/00000000000000000006
     0 vault/2cd0f9f1bffe35bb0e52bfbafc4ec4dd/o/e6d08f160002fd06963dcec18c1850569c20bc78126ee75e912c521f87c32cfd/00000000000000000005
    21 vault/stream/body
```

The keys are a bucket's, each object that is created once a folder under its
key holding it as `body`. Batches are filled under `.efema-temp/`, which is
empty once each is in place; a device that stopped halfway leaves a folder
there that nothing reads.

## A device that only reads

A login the share lets read and not write reads the stream and writes
nothing: the probe's move is refused, the device learns it only reads, and
nothing it pushes is kept to be sent - as with a relay key that reads. In
Apache, a second user that may only read:

```apache
<Directory "/dav">
    Dav On
    AuthType Basic
    AuthName "notes"
    AuthUserFile /usr/local/apache2/conf/users
    <Limit GET HEAD OPTIONS PROPFIND>
        Require user me phone
    </Limit>
    <LimitExcept GET HEAD OPTIONS PROPFIND>
        Require user me
    </LimitExcept>
</Directory>
```

```console
$ MINI_VAULT_DAV_PASSWORD='the reader password' mini-vault --dav http://127.0.0.1:28080/notes --dav-user efema-reader --folder ./phone --state ./phone-state sync --once
applied 7 change(s), sent 0
conflict: both versions kept, the other one as notes/plan (conflict c5e4d6b3).md
$ MINI_VAULT_DAV_PASSWORD='the reader password' mini-vault --dav http://127.0.0.1:28080/notes --dav-user efema-reader --folder ./phone --state ./phone-state doctor
relay    http://127.0.0.1:28080/notes - answered in 10 ms
access   reads only - no quota
stream   vault - stream 2cd0f9f1, epoch 1, 8 entries
cursor   at 8 - up to date
queue    empty
key      e2090e63b283dcc8 - locked 2026-12-02 (today), argon2id 64 MiB × 3 × 4
device   f2402133
epoch    1 - written, and read up to
```

Apache answers such a login's write with `401`, as it answers a wrong
password; efema tells the two apart by asking whether the login reads the
folder, and says which it was.

## What it costs

A share bills nothing by the request, but every request is a round trip to
it. What efema asks of a share:

| Operation | Requests |
| --- | --- |
| A push of one batch | the stream's record (`GET`); the head - a `GET` of the next place when the device knows the newest batch, else a listing of the batches (`PROPFIND`) and a `GET` of the newest; the batch's offers (`PROPFIND`); the offer (`PUT`); the batch - a folder made for it (`MKCOL`), its body (`PUT`) and the move into place (`MOVE`) |
| A pull with nothing new | the record and the head |
| A pull with entries | as above, and a `GET` for each batch read |
| A wait | the record and the head once; then the record and the next place (`GET` each) every five seconds, for each stream watched |
| The limits, and the first write of a run | the probe: a folder, its body and a move - refused, the probe being there, so the folder is deleted (`DELETE`) |

A share lists a folder whole, with no way to ask for the first name only: a
listing of a stream's batches grows with the stream, by some 250 bytes a
batch from Apache. A device that follows a stream seldom lists it - once it knows the
newest batch, it looks for the next one by its name - but a device that
joins a long stream, or loses a place to another writer, reads the whole
list once.

What is kept is the entries - sealed, compressed first - and per batch a few
hundred bytes of framing, a folder, plus one empty file per offer. Nothing is
ever deleted: the stream only grows, as on a relay.

## A share, a bucket or a relay

| | A share | A bucket | A relay |
| --- | --- | --- | --- |
| Something to run | nothing, if a share is at hand | nothing | `efema-server`, behind an HTTPS proxy |
| A waiting device learns of a write | within five seconds | within five seconds | at once |
| What keeps the order | a folder moved onto a free name | an object created only if none is there | the relay |
| Who can reach the streams | whoever has a login to the folder - the share decides what they may do | whoever has credentials to the bucket | an access key per device, to one space |
| The secret on the network | the password, in every request, inside HTTPS | never: requests are signed | the access key, inside HTTPS |
| Who sees names, sizes and times | the share's owner | the bucket's owner, and the service | the relay's operator |
| Who can read the entries | nobody without the stream's key | nobody without the stream's key | nobody without the stream's key |

The [threat model](/efema/concepts/threat-model/#on-a-share) has what a
share's owner can and cannot do.

## Related

- [A stream in a bucket or on a share](/efema/reference/bucket/#on-a-webdav-share) -
  the folders, their keys and what each holds.
- [Without a server](/efema/guides/without-a-server/) - an S3 bucket in the
  relay's place.
- [Moving a stream](/efema/guides/moving-a-stream/) - from a relay or a
  bucket onto a share, or back, with the devices going on from where they
  stood.
- [Syncing an app](/efema/guides/syncing-an-app/) - the client library.
