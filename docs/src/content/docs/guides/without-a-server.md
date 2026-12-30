---
title: Without a server
description: Sync through an S3 bucket - Amazon's, MinIO, or another service that speaks S3 - with nothing of your own to run, and what changes against a relay.
---

A relay is a server someone runs. A bucket is a relay nobody has to run: an S3
bucket - Amazon's, a MinIO of your own, or another service that speaks the S3
protocol - and credentials for it are all the devices need. They keep the
stream in it themselves, with the same seal, the same one order for everyone,
the same cursors and the same exactly-once writing as through a relay.

What keeps the order is the one thing S3 does atomically: creating an object
only if there is none under its key (`If-None-Match: *`). Every batch is
created under its first position that way, so two devices can never put two
batches in one place. [A stream in a bucket](/efema/reference/bucket/) has the
whole layout.

A WebDAV share - a NAS, a hosted drive - can stand there too:
[Through a WebDAV share](/efema/guides/through-a-webdav-share/).

## What the bucket needs

- **To refuse to create an object that is there.** Amazon S3 does, since
  2024, and so do the services [checked below](#services-checked) but one.
  Some services that speak S3 take the header and ignore it. efema finds out
  before it writes anything: it creates the object `.efema-probe` - twice, if
  it was not there - and refuses to write to a bucket that lets the second
  creation through, rather than fork a stream there without a word.
- **To show a write to every read after it**, listings included. Amazon S3
  does, and so do the services checked below.
- **A bucket for the app's streams** - or a prefix in one that several apps
  or people share. A stream lives under its name, at the bucket's root or
  under the prefix it is given.

The credentials are an access key's id and secret, as the service issues them.
The secret never leaves the device: each request carries a signature made
with it (Signature Version 4). Credentials handed out for an hour - with a
session token, replaced before they run out - are on
[Temporary credentials](/efema/guides/temporary-credentials/).

## Services checked

On every push to efema, CI starts each of these services in its newest
release and runs the bucket's tests against it - two devices syncing,
writers at once, one batch sent from several places at once, every answer of
an append lost on the way, a device that only reads, credentials held to a
prefix, a bucket that is not there - at [both forms](#which-address) of the
bucket's address, and the first sync of a folder of 5080 files, up and down:

| Service | `If-None-Match: *` | On every push | Temporary credentials |
| --- | --- | --- | --- |
| [MinIO](https://github.com/minio/minio) | kept | every test, the first sync | its STS: every test, and credentials waited out until they run out |
| [SeaweedFS](https://github.com/seaweedfs/seaweedfs) | kept | every test, the first sync | no STS |
| [RustFS](https://github.com/rustfs/rustfs) | kept | every test, the first sync | its STS: every test, and credentials waited out until they run out |
| [Versity Gateway](https://github.com/versity/versitygw) | kept | every test, the first sync | no STS |
| [Garage](https://garagehq.deuxfleurs.fr) | **ignored** | that efema writes nothing there - no stream, no batch, the first sync refused | no STS |

Garage, as of 2.6, takes the header and writes over what is there, so a
second device could put its batch where the first one's is. efema finds that
out with its probe, refuses to write there, and says why.

Where the services differ, efema takes the difference in one way for all of
them, with nothing to set - why, in
[ADR 0025](https://github.com/lacodda/efema/blob/main/docs/adr/0025-a-bucket-is-checked-against-five-services-with-no-setting-per-service.md):

- **A refusal that says no more than "not allowed".** Garage answers a wrong
  secret so, and SeaweedFS a bucket that is not there - the same
  `403 AccessDenied` as a write a device may not make. efema takes a refused
  write for credentials that only read only when the same credentials can
  read the bucket; otherwise the device is refused, and told the service's
  reason.
- **An empty object.** Amazon S3, by its documentation, refuses a `PUT` that
  does not say how long it is; the services above let it pass. efema says that
  an empty object is empty since 0.15. An older release does not, and what it
  pushes to such a service waits on the device. (`rclone serve s3` refuses it
  too, but is not a place for a stream: as of 1.76 it lists an object before it
  can be read.)
- **A missing object that is "not allowed".** Asked by credentials that may
  not list the whole bucket, RustFS, from 1.1, does not say that an object is
  missing - nor, by its documentation, does Amazon S3; efema learns it from a
  listing of that key
  ([Under a prefix](#under-a-prefix)).
- **A session token refused in other words.** RustFS answers a token it does
  not take with `400 InvalidRequest`, not with S3's codes for a token. A
  request that carried a token and is refused so is a refusal of the
  credentials: efema asks for the next ones and sends it again, as for any
  credentials the bucket stopped taking.
- **An object half made, in a listing.** RustFS lists an object that is
  being written - by several devices at once, as an offer can be - as its
  key with a `/` at the end; Versity's gateway lists a temporary
  name beside it that starts with a dot. No key efema writes looks like
  either, so such a listing is read again after a pause until the object is
  whole, rather than read with the key left out: an offer left out could let
  a batch be written twice.
- **What an admin's credentials may do.** SeaweedFS makes a bucket that is
  not there on the first write of an admin's credentials: give an app
  credentials that are not an admin's, or a mistyped bucket becomes a new,
  empty one. It grants a prefix as `Read:<bucket>/<prefix>/*` (and `Write:`,
  `List:`) in its identities; Versity's gateway grants one by a bucket policy
  that names the access key; MinIO and RustFS take the policy shown
  [under a prefix](#under-a-prefix); Garage grants whole buckets only.

**Run by hand too**, with mini-vault, the example app, against each of them
on one machine: a laptop, a desktop and a phone whose credentials only read,
through MinIO, SeaweedFS, RustFS and Versity's gateway - a conflict kept both
ways, the three folders the same in the end - and the first sync into Garage
refused, with its reason. **Not checked at all:** Amazon S3 and Cloudflare
R2 - both document `If-None-Match: *` on a write, and the probe checks that
it is refused once before efema writes; nothing here has run against either.

The probe cannot see everything. It creates an object twice, one creation
after the other; a service that checks the condition when a request arrives
and writes when its body has arrived refuses that, and still lets two
creations that start together both through - Apache's WebDAV does exactly
that ([Through a WebDAV share](/efema/guides/through-a-webdav-share/)). For
a service not in the table, run the bucket's tests against it before several
devices write there: they take any bucket from the environment, as the head
of [`tests/bucket.rs`](https://github.com/lacodda/efema/blob/main/crates/efema/tests/bucket.rs)
says, and `writers_at_once_land_whole_batches_in_one_order` and
`a_batch_sent_from_several_places_at_once_lands_once` are the ones that
catch it.

## Open a stream

`Bucket` takes the place of `Relay`, and everything else is the same:

```rust
use efema::{Bucket, Client, Credentials, Epoch, Secret, State};

let state = State::open(data_dir.join("sync.sqlite3"))?;
let credentials = Credentials::new(key_id, secret);
let bucket = Bucket::new("https://notes.s3.eu-central-1.amazonaws.com", "eu-central-1", credentials)?;
let notes = Client::open(
    bucket,
    &state,
    "notes".parse()?,
    Epoch(1),
    Secret::Passphrase(passphrase.as_bytes()),
)
.await?;
```

- **The address is the bucket's own**, in [whichever form](#which-address)
  the service gives. `https://`, or plain `http://` to this machine only, as
  for a relay.
- **The region** is the bucket's: what Amazon shows next to it, `auto` for
  Cloudflare R2, `us-east-1` for MinIO unless it was set otherwise.

[Syncing an app](/efema/guides/syncing-an-app/) goes on from here - push,
pull, acknowledge, wait, doctor - word for word.

### Which address

A bucket has one or both of two addresses, and it is the same bucket at either:
a stream begun at one goes on at the other.

| The bucket is | Address | Take it for |
| --- | --- | --- |
| the host | `https://<bucket>.s3.<region>.amazonaws.com` | Amazon S3, which recommends this form |
| the path | `https://<account>.r2.cloudflarestorage.com/<bucket>`, `https://s3.example.com/<bucket>` | Cloudflare R2, and a service of your own: it needs nothing set up |

- **An Amazon bucket with a dot in its name** needs the path form,
  `https://s3.<region>.amazonaws.com/<bucket>`: Amazon's certificate covers one
  name before `s3`, so the host form is refused as a certificate for another
  host.
- **A service of your own serves the host form** once it is told its domain, and
  a DNS record and a certificate cover every name under it. The setting is
  `MINIO_DOMAIN` in MinIO, `-s3.domainName` in SeaweedFS,
  `RUSTFS_SERVER_DOMAINS` in RustFS, `--virtual-domain` in Versity's gateway
  and `root_domain` in Garage.
- **On this machine** the host form is `http://<bucket>.localhost:9000`, with
  the domain set to `localhost`. No DNS record is needed: efema takes
  `localhost` and every name under it for this machine, and asks no resolver.

## A folder, through a bucket

`mini-vault`, the [example app](/efema/guides/a-synced-folder/), syncs through
a bucket with `--bucket` and the region; it reads the credentials from the
variables every S3 tool reads - `AWS_SESSION_TOKEN` among them, when they
are temporary:

```console
$ export AWS_ACCESS_KEY_ID=… AWS_SECRET_ACCESS_KEY=… AWS_REGION=us-east-1
$ export MINI_VAULT_PASSPHRASE='several random words, not these'
$ mini-vault --bucket http://127.0.0.1:9000/notes --folder ./laptop --state ./laptop-state sync --once
applied 0 change(s), sent 3
$ mini-vault --bucket http://127.0.0.1:9000/notes --folder ./desktop --state ./desktop-state sync --once
applied 3 change(s), sent 0
$ mini-vault --bucket http://127.0.0.1:9000/notes --folder ./desktop --state ./desktop-state sync --once
applied 0 change(s), sent 1
$ mini-vault --bucket http://127.0.0.1:9000/notes --folder ./laptop --state ./laptop-state sync --once
applied 0 change(s), sent 2
conflict: both versions kept, the other one as notes/plan (conflict b2301866).md
$ mini-vault --bucket http://127.0.0.1:9000/notes --folder ./laptop --state ./laptop-state doctor
relay    http://127.0.0.1:9000/notes - answered in 11 ms
access   reads and writes - no quota
stream   vault - stream 1830002e, epoch 1, 7 entries
cursor   at 5 - 2 entries to read
queue    empty
key      40bc9d631aa2ae73 - locked 2026-10-23 (today), argon2id 64 MiB × 3 × 4
device   8b2fd1d0
epoch    1 - written, and read up to
```

The same run as [through a relay](/efema/guides/a-synced-folder/), the same
merge. What the bucket holds after it - the probe, the stream's record, four
batches, and the empty offers made before each of them, none of it readable:

```console
$ mc ls --recursive live/notes
[2026-10-23 17:16:44 UTC]   135B STANDARD .efema-probe
[2026-10-23 17:16:45 UTC]   341B STANDARD vault/1830002e23535c313fea91b3aeb5c902/b/99999999999999999993
[2026-10-23 17:16:44 UTC]   202B STANDARD vault/1830002e23535c313fea91b3aeb5c902/b/99999999999999999994
[2026-10-23 17:16:44 UTC]  47KiB STANDARD vault/1830002e23535c313fea91b3aeb5c902/b/99999999999999999997
[2026-10-23 17:16:44 UTC]   218B STANDARD vault/1830002e23535c313fea91b3aeb5c902/b/99999999999999999998
[2026-10-23 17:16:44 UTC]     0B STANDARD vault/1830002e23535c313fea91b3aeb5c902/o/23864e5bffcf8611e216d79e0b6533d87b0f4874e4c6d430af97468b5d0e95f4/00000000000000000005
[2026-10-23 17:16:44 UTC]     0B STANDARD vault/1830002e23535c313fea91b3aeb5c902/o/4457df98e42d72bab9f2a5fc34f1322b24da7ef8f073fd164af4a448ec1d8687/00000000000000000001
[2026-10-23 17:16:45 UTC]     0B STANDARD vault/1830002e23535c313fea91b3aeb5c902/o/8acabac751f35058304c44b54d2740c9133a0383ffa7ea5a3e3012c526b426dc/00000000000000000006
[2026-10-23 17:16:44 UTC]     0B STANDARD vault/1830002e23535c313fea91b3aeb5c902/o/da4b8b78a41ac5f3e8b2d397627106d322d6a39633b9e524083429fc075b9844/00000000000000000002
[2026-10-23 17:16:44 UTC]    21B STANDARD vault/stream
```

A batch's key is the position of its first entry with its digits written from
nines - `99999999999999999998` is position 1 - so the newest batch lists
first.

## A device that only reads

Credentials whose policy lets them list and get the bucket's objects and put
none read the stream and write nothing: the probe's creation is refused, the
device learns it only reads, and nothing it pushes is kept to be sent - as
with a relay key that reads. An Amazon S3 policy for it, or the same in
MinIO:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": ["s3:GetObject", "s3:ListBucket"],
      "Resource": ["arn:aws:s3:::notes", "arn:aws:s3:::notes/*"]
    }
  ]
}
```

```console
$ mini-vault --bucket http://127.0.0.1:9000/notes --folder ./phone --state ./phone-state sync --once
applied 6 change(s), sent 0
conflict: both versions kept, the other one as notes/plan (conflict b2301866).md
$ mini-vault --bucket http://127.0.0.1:9000/notes --folder ./phone --state ./phone-state doctor
relay    http://127.0.0.1:9000/notes - answered in 9 ms
access   reads only - no quota
stream   vault - stream 1830002e, epoch 1, 7 entries
cursor   at 7 - up to date
queue    empty
key      40bc9d631aa2ae73 - locked 2026-10-23 (today), argon2id 64 MiB × 3 × 4
device   15ff8173
epoch    1 - written, and read up to
```

Credentials that write need `s3:PutObject` as well; efema never deletes.

## Under a prefix

One bucket can hold the streams of several apps or people, each under a
prefix of its own, with credentials that reach only theirs. `Bucket::within`
gives the prefix; everything efema keeps is under it, the probe included:

```rust
let bucket = Bucket::new("https://s3.eu-central-1.amazonaws.com/shared", "eu-central-1", credentials)?
    .within("apps/notes")?;
```

A policy that holds credentials to the prefix `apps/notes/` - reading,
writing, and listing only there:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": ["s3:GetObject", "s3:PutObject"],
      "Resource": ["arn:aws:s3:::shared/apps/notes/*"]
    },
    {
      "Effect": "Allow",
      "Action": ["s3:ListBucket"],
      "Resource": ["arn:aws:s3:::shared"],
      "Condition": { "StringLike": { "s3:prefix": ["apps/notes/*"] } }
    }
  ]
}
```

Outside the prefix such credentials write nothing and read nothing: a device
given the bucket without its prefix is refused there, as `forbidden`.

A service may answer such credentials "access denied" about an object that is
not there, so as not to say that it is not: RustFS does since 1.1, and
Amazon's documentation has S3 do so to whoever may not list the bucket. efema
then asks for a listing of that one key, which the policy above allows: one
`LIST` more for each look at a place no batch has
taken yet, which a device that waits makes every five seconds. A second
statement that allows `s3:ListBucket` without the condition saves them, and
shows such credentials the names of everything in the bucket.
`mini-vault` takes the prefix as `--prefix`;
the [move into a bucket](/efema/guides/moving-a-stream/#with-the-example-app)
puts a stream under one.

## What it costs

S3 bills by the request and by what is kept. What efema asks of a bucket:

| Operation | Requests |
| --- | --- |
| A push of one batch | the stream's record (`GET`), the head, below, the batch's offers (`LIST`), the batch's offer and the batch (`PUT` each) |
| The head | a `HEAD` of the place after the newest batch the device knows, and of the next ones for up to three batches of others. For a device further behind, or one that knows nothing, a `LIST` of one key and a `HEAD` of it |
| A pull with nothing new | the record (`GET`) and the head |
| A pull with entries | as above, and a `GET` for each batch read |
| A wait | the record and the head once; then the record (`GET`) and the next place (`HEAD`) every five seconds, for each stream watched |
| The limits, and the first write of a run | one `PUT` of the probe |

`LIST` and `PUT` are the dearer kind on every service that bills by the
request, `GET` and `HEAD` the cheap one. A device that waits all day on one
stream makes some 35,000 cheap requests. Contention adds a few: a writer that
loses a place to another reads the head again and tries the next one. None of it
grows with the stream: the newest batch lists first, and one key is all a
device asks for.

What is kept is the entries - sealed, compressed first - and per batch a few
hundred bytes of framing and metadata, plus one empty object per offer.
Nothing is ever deleted: the stream only grows, as on a relay.

## A bucket or a relay

| | A bucket | A relay |
| --- | --- | --- |
| Something to run | nothing | `efema-server`, behind an HTTPS proxy |
| A waiting device learns of a write | within five seconds | at once |
| Who can reach the streams | whoever has credentials to the bucket - the service's own policies decide what they may do, and [for how long](/efema/guides/temporary-credentials/) | an access key per device, to one space, revoked with one command |
| Limits | the protocol's defaults; no quota the client can see | each key held to the operator's limits, announced |
| Who sees names, sizes and times | the bucket's owner, and the service | the relay's operator |
| Who can read the entries | nobody without the stream's key | nobody without the stream's key |

The [threat model](/efema/concepts/threat-model/#in-a-bucket) has what a
bucket's owner can and cannot do.

## Related

- [A stream in a bucket](/efema/reference/bucket/) - the objects, their keys
  and what each holds.
- [Temporary credentials](/efema/guides/temporary-credentials/) - a session
  token, and credentials replaced before they run out.
- [Through a WebDAV share](/efema/guides/through-a-webdav-share/) - a folder
  on a share in the bucket's place.
- [Moving a stream](/efema/guides/moving-a-stream/) - from a relay into a
  bucket, or back, with the devices going on from where they stood.
- [Syncing an app](/efema/guides/syncing-an-app/) - the client library.
