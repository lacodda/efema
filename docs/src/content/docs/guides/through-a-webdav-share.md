---
title: Through a WebDAV share
description: Sync through a folder on a WebDAV share - a Nextcloud, a NAS, a hosted drive - with nothing to run, which servers it is checked against, and what it costs.
---

A WebDAV share is a folder on a disk someone else runs - a Nextcloud, a NAS at
home, a hosted drive - reached over HTTPS with a login.
Like a [bucket](/efema/guides/without-a-server/), it can stand where the
relay stands: the devices keep the stream in the folder themselves, with the
same seal, the same one order for everyone, the same cursors and the same
exactly-once writing as through a relay.

WebDAV has no write that creates a file only if nothing is there and that
two writers can never both win. Apache takes the header that asks for one
(`If-None-Match: *`) and let eleven uploads of sixteen through at once.
Nextcloud and ownCloud can let two writers move a folder onto one free name. So
efema fills each batch in a folder of its own, where nothing reads, and moves
it into place whole, one writer at a time: a writer first claims the place, and
the others wait until it is taken. Two devices can never put two batches in one
place, and one that disappears halfway holds the others up for five seconds.
[A stream in a bucket or on a share](/efema/reference/bucket/#on-a-webdav-share)
has the steps, and [ADR 0030](https://github.com/lacodda/efema/blob/main/docs/adr/0030-one-writer-at-a-time-on-a-share.md)
what we measured.

## Servers checked

On every change efema's tests run against the newest release of these four.
Several writers go at one place at once, connections are torn at every point,
and the first sync of 5080 files goes up and down:

| Server | Address of a folder | Good to know |
| --- | --- | --- |
| Apache, `mod_dav` | wherever its `<Directory>` is, `https://nas.home.arpa/dav/notes` | the server under many a NAS. A second login that only reads: [below](#a-device-that-only-reads) |
| `rclone serve webdav` | `https://nas.home.arpa/notes` | one login; a second server with `--read-only` for a device that [only reads](#a-device-that-only-reads) |
| Nextcloud | `https://cloud.example.com/remote.php/dav/files/<user>/notes` | make an app password under Settings, Security. A folder shared with another user for reading is at that user's own address |
| ownCloud Infinite Scale | `https://cloud.example.com/remote.php/webdav/notes` | takes a user and a password only with `PROXY_ENABLE_BASIC_AUTH=true` |

There is no setting for which server it is: they are all written to the same
way. **Nextcloud and ownCloud need efema 0.15 on every device**: older releases
cannot begin a stream there, and do not read
[the layout](/efema/reference/bucket/#on-a-webdav-share) 0.15 gives a new one on
any share. A stream an older release began goes on as it was, whichever
release writes to it.

## What the share needs

Any other server will do that does these, and most do:

- **Let one of two win**, when two requests move the same folder away, or make
  a folder under one name.
- **Refuse a move onto a name that has been taken** (`Overwrite: F`). Before it
  writes anything, efema moves a folder onto `.efema-probe` twice, and writes
  nothing to a share that lets the second move through.
- **Show a write to every read after it**, listings included.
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
applied 0 change(s), sent 2
conflict: both versions kept, the other one as notes/plan (conflict eac92632).md
$ mini-vault --dav http://127.0.0.1:28080/notes --dav-user efema-test --folder ./laptop --state ./laptop-state doctor
relay    http://127.0.0.1:28080/notes - answered in 41 ms
access   reads and writes - no quota
stream   vault - stream fa4fbaf7, epoch 1, 7 entries
cursor   at 5 - 2 entries to read
queue    empty
key      382682e7d1dbfa32 - locked 2026-12-30 (today), argon2id 64 MiB × 3 × 4
device   602fc8d8
epoch    1 - written, and read up to
```

The same run as [through a relay](/efema/guides/a-synced-folder/), the same
merge. What the share holds after it, on the server's disk - the probe, the
stream's record, four batches each in a folder of its own, and the empty
offers made before each of them, none of it readable:

```console
$ find notes -type f -printf '%6s %P\n'
   140 .efema-probe/body
   403 vault/fa4fbaf79f19c8e8121b8bbf1b9bded6/b/99999999999999/99/99/93/body
   269 vault/fa4fbaf79f19c8e8121b8bbf1b9bded6/b/99999999999999/99/99/94/body
   420 vault/fa4fbaf79f19c8e8121b8bbf1b9bded6/b/99999999999999/99/99/97/body
   294 vault/fa4fbaf79f19c8e8121b8bbf1b9bded6/b/99999999999999/99/99/98/body
     0 vault/fa4fbaf79f19c8e8121b8bbf1b9bded6/o/0bee4a1355bd3bd6081015bd92882481aedd43e4fa015444c5f98ac140f1066f/00000000000000000005
     0 vault/fa4fbaf79f19c8e8121b8bbf1b9bded6/o/82e1e11e2b5586076f2c0a8fa8bd1f11839658af6971234f4712f7ea6e2522f1/00000000000000000006
     0 vault/fa4fbaf79f19c8e8121b8bbf1b9bded6/o/bb6d10cd3da95c757d54b823f5210925741354c4855a5ab92f77d338280483fc/00000000000000000002
     0 vault/fa4fbaf79f19c8e8121b8bbf1b9bded6/o/d5c0ce83d89c60611891738b64e6a8a5c8502c8e8f70af1683e3a025f420d4de/00000000000000000001
    21 vault/stream/body
```

Each object that is created once is a folder holding it as `body`, and the
batches lie in folders by their position, its digits written from nines, so the
newest one is under the first name of each folder.
[A stream in a bucket or on a share](/efema/reference/bucket/#on-a-webdav-share)
has the whole layout. Two kinds of folder hold no files, so `find -type f` does
not list them:

- **`.efema-temp/`** is where batches are filled. A device that stopped halfway
  leaves a folder there that nothing reads. While no device writes, it can be
  deleted.
- **`c/`**, in the stream's folder and in the one below it, has an empty folder
  for each object: the claims that keep two writers off one place. Leave them.

## A device that only reads

A login the share lets read and not write reads the stream and writes
nothing: the device learns it from the probe, and nothing it pushes is kept to
be sent - as with a relay key that reads.

In Apache, a second user that may only read:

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

rclone serves a folder to one login, so a second server in front of the same
folder is for reading:

```console
$ rclone serve webdav /srv/dav --read-only --dir-cache-time 0s --addr 127.0.0.1:28081 --user efema-reader --pass 'the reader password'
```

`--dir-cache-time 0s` matters: rclone keeps a folder's listing for five minutes
otherwise, and the reader would hear of the other server's writes that late.

Either way the device reads:

```console
$ export MINI_VAULT_DAV_PASSWORD='the reader password'
$ mini-vault --dav http://127.0.0.1:28081/notes --dav-user efema-reader --folder ./phone --state ./phone-state sync --once
applied 6 change(s), sent 0
conflict: both versions kept, the other one as notes/plan (conflict eac92632).md
$ mini-vault --dav http://127.0.0.1:28081/notes --dav-user efema-reader --folder ./phone --state ./phone-state doctor
relay    http://127.0.0.1:28081/notes - answered in 23 ms
access   reads only - no quota
stream   vault - stream fa4fbaf7, epoch 1, 7 entries
cursor   at 7 - up to date
queue    empty
key      382682e7d1dbfa32 - locked 2026-12-30 (today), argon2id 64 MiB × 3 × 4
device   a01cd897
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
| A push of one batch | the stream's record (`GET`); the head, below; the batch's offers (`PROPFIND`); the offer - a folder (`MKCOL`) and an empty file (`PUT`); the batch - a folder made for it (`MKCOL`), its body (`PUT`), the claim on its place (`MKCOL`), the move into the claim (`MOVE`), a look that no one passed it (`PROPFIND`) and the move into place (`MOVE`) |
| The head | a `GET` of the place after the newest batch the device knows, and of the next ones for up to three batches of others. For a device further behind, or one that knows nothing, four listings (`PROPFIND`) and a `GET` of the first 16 KiB of the newest batch |
| A pull with nothing new | the record and the head |
| A pull with entries | as above, and a `GET` for each batch read |
| A wait | the record and the head once; then the record and the next place (`GET` each) every five seconds, for each stream watched |
| The limits, and the first write of a run | the probe: a folder, its body and a move - refused, the probe being there, so the folder is deleted (`DELETE`) |

**A long stream costs what a short one does.** A share lists a folder whole, so
the batches lie in folders of a hundred, and a device finds the newest one by
listing four of them. Measured on Apache, a device that starts and finds nothing
new:

| Batches in the stream | Down | It takes |
| --- | --- | --- |
| 1 000 | 6.6 KB | 4.5 ms |
| 10 000 | 4.1 KB | 4.5 ms |
| 100 000 | 6.6 KB | 4.5 ms |

What counts is how long the server takes for one request: a start is six of
them. ownCloud and Nextcloud, on a machine of the same kind, take 0.2 to 0.4 s
for it, at any length as well.

A stream that an older release began keeps its batches in one folder, and that
folder is listed whole: 27.6 MB at 100 000 batches. Moved to another place with
[a copy](/efema/guides/moving-a-stream/), it is laid out the new way there.
[ADR 0031](https://github.com/lacodda/efema/blob/main/docs/adr/0031-a-long-stream-on-a-share-is-kept-in-folders.md)
has the whole measurement.

What is kept is the entries - sealed, compressed first - and per batch a few
hundred bytes of framing, a folder, its empty claim, an empty file in a folder
for each offer. Nothing is ever deleted: the stream only grows, as on a relay.

## A share, a bucket or a relay

| | A share | A bucket | A relay |
| --- | --- | --- | --- |
| Something to run | nothing, if a share is at hand | nothing | `efema-server`, behind an HTTPS proxy |
| A waiting device learns of a write | within five seconds | within five seconds | at once |
| What keeps the order | a folder moved onto a free name by one writer at a time | an object created only if none is there | the relay |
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
