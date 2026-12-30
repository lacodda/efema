---
title: A stream in a bucket or on a share
description: How a stream is kept in an S3 bucket or on a WebDAV share - the objects, their keys and bodies, and how a batch is appended, read and waited for without a server.
---

How devices keep a stream in an S3 bucket, or on a WebDAV share, with no
relay in between. The Rust implementations are `efema::Bucket` and
`efema::WebDav`; this page is the same contract for anyone writing a client
in another language. Everything below is the bucket's;
[On a WebDAV share](#on-a-webdav-share) has what is different there. Every
device that syncs a stream reads what every other one wrote, so the layout is a
format like the [protocol](/efema/reference/protocol/): it has a number, and a
stream laid out in one a client does not know is not read as another.

The batches, entries, cursors, chain and batch key are the protocol's own -
the same CBOR, the same formulas. Only where they are kept differs.

## Objects

| Key | Body | Created |
| --- | --- | --- |
| `.efema-probe` | a line of text | by every client, to check the bucket |
| `<stream>/stream` | the stream's [record](#record) | once, by the stream's first batch |
| `<stream>/<id>/b/<first, from nines>` | a [stored batch](#stored-batch) | once per batch |
| `<stream>/<id>/o/<batch key>/<first>` | nothing | before each attempt to put a batch at `first` |

`<stream>` is the stream's name, `<id>` its identity and `<batch key>` the
[batch key](/efema/reference/protocol/#the-batch-key), in lowercase
hexadecimal. A position in a key has twenty decimal digits - as many as the
largest one; `<first>` in an offer is written as it is, zero-padded, and in a
batch's key **from nines**: each digit `d` as `9 - d`. Position 1 is
`99999999999999999998`, position 10 is `99999999999999999989`.

So a listing of `<stream>/<id>/b/`, which S3 returns in the order of the
keys, starts with the newest batch.

The keys may be under a **prefix** - `apps/notes/` before each of them, the
probe included - so one bucket holds the streams of several apps or people,
each with credentials that reach only its own. The prefix is where a client is
told to look; nothing in the objects names it, and the layout under it is the
same. A prefix is parts of letters, digits, `-`, `_` and `.` between slashes,
none of them `.` or `..`.

Every object above except the offers is created with `If-None-Match: *` - and
only if there is none under its key. The offers are written plainly. Nothing
is ever deleted.

No key ends with `/`. A listing that shows one caught an object half made -
RustFS lists an object being written so - and is read again after a pause,
until it shows none; a client never reads such a listing with the key left
out, since an offer missed is a batch that can land twice.

## Requests

Every request is signed with the credentials' secret - AWS Signature Version
4, for the service `s3`, the payload's SHA-256 in `x-amz-content-sha256` -
and carries the signature, never the secret. Temporary credentials add one
header, signed like the rest:

| Header | Value |
| --- | --- |
| `x-amz-security-token` | the session token the credentials were handed out with |

A request refused because of the credentials themselves - `ExpiredToken`,
`InvalidToken`, `InvalidAccessKeyId` and their kin, or a `401` with no body -
was not looked at by the bucket: signed with other credentials, it is the same
request. `efema::Bucket` asks
its provider for them and sends it once more
([Temporary credentials](/efema/guides/temporary-credentials/)). So is a
request that carried a session token and is refused as not valid -
`400 InvalidRequest`, or a bare `400` to a `HEAD` - which is how RustFS
refuses a token it does not take: the requests above are valid on every
service, so what is not valid in one is its token. Refused so again, it is
`unauthorized`.

S3 says that an object is missing only to credentials that may list the whole
bucket. To others - held to a prefix, say - it answers `403 AccessDenied`, as
for an object that is there and not theirs; to a `HEAD`, a bare `403`, as it
answers credentials that ran out. After a `403` to a `GET` or a `HEAD` of an
object, a client lists that key: the first page of a listing with the whole
key as `prefix`. Listed: the object is there - a `HEAD` is sent once more, in
case the listing brought other credentials, and a refusal after that is
`forbidden`. Not listed: there is no such object. A listing that is refused
is a refusal: the credentials do not read there.

## Record

The stream's incarnation, and the layout it is in:

| Key | Field | Type | Meaning |
| --- | --- | --- | --- |
| 0 | `id` | identity | the stream's identity: 16 random bytes, drawn by the device that created the record - or the identity of the stream a copy brought here |
| 1 | `format` | uint | the layout: `1` in a bucket, `2` on a share |

A client that finds a `format` it does not know reads nothing of the stream. A
stream stays in the layout its record names.

## Stored batch

| Key | Field | Type | Meaning |
| --- | --- | --- | --- |
| 0 | `first` | uint | the position of the batch's first entry |
| 1 | `previous` | link | the chain's link at `first - 1`: the stream's genesis link for the first batch |
| 2 | `batch` | [batch](/efema/reference/protocol/#batch) | the batch as its writer sent it, without `stream` |

Each entry's position and link follow from these: the `n`-th entry is at
`first + n`, and its link is computed from the one before it, starting from
`previous`, by [the chain](/efema/reference/protocol/#the-chain).

The object's metadata says what a reader needs without the body:

| Header | Value |
| --- | --- |
| `x-amz-meta-efema-last` | the position of the batch's last entry |
| `x-amz-meta-efema-epoch` | its epoch |
| `x-amz-meta-efema-link` | the link at its last entry |
| `x-amz-meta-efema-key` | the batch key |

A batch whose body and metadata disagree - any of the four, or its first
position and its key - is not read.

## Appending

To append a batch to `<stream>`:

1. Read the record. If the batch names an identity, the record must have it:
   otherwise the batch is refused with `stream_replaced`, or with
   `stream_not_found` if there is no record - unless the batch's `first` is 1:
   then it creates the record with that identity, the first batch of a copy.
   A batch that names none creates the record if there is none, with an
   identity drawn for it. A record is created with `If-None-Match: *`; if
   another device created it first, its identity is the stream's.
2. Find the head: the newest batch is the first key of a listing of
   `<stream>/<id>/b/`, its last position and link in its metadata. A stream
   with no batch has head 0, the genesis link and epoch 0. A client that knows
   a batch need not list: if nothing is at the place after it, that batch is
   the newest, and if something is, it may look on from there.
3. List `<stream>/<id>/o/<batch key>/`. If a batch at one of the positions
   offered there has this batch key, the batch is in the stream: answer with
   where it landed, as `repeated`.
4. A batch whose `first` is not `head + 1` is refused with `out_of_place`, and
   `head`. A batch in an epoch below the head's is refused with
   `epoch_behind`.
5. Write the offer `<stream>/<id>/o/<batch key>/<head + 1>`.
6. Create the batch at `head + 1` with `If-None-Match: *`. Created: answer
   with its positions. Refused with `412`: another batch has the place - read
   the head again and go back to step 3. (`409` means another creation of the
   same key is under way: try the same request again.)

Step 3 comes after step 2, and again after every place lost: a batch at or
below the head a writer saw was created after its offer, so the offer is
there to be listed. Looked for before the head, two sendings of one batch
could each miss the other.

A batch is refused when it is larger than the protocol's
[defaults](/efema/reference/protocol/#ceilings-and-defaults) - 16 MiB as CBOR,
8 MiB for an entry - with `too_large`, as on a relay.

## Reading

To read after a cursor at position `p`:

1. Read the record: the cursor's identity must be the record's
   (`stream_replaced`).
2. Find the head, as for appending. A cursor past it is `cursor_ahead`.
3. Find the batch that holds `p`: the first key of a listing of
   `<stream>/<id>/b/` that starts after the key of `p + 1`. The cursor's link
   must be the one at `p` - from the metadata when `p` is the batch's last
   position, else computed from its body - or it is `cursor_diverged`.
4. Read on from `p + 1`: the rest of that batch, then the batch at the last
   position plus one, and so on, to the head or the page's end - its `limit`
   in entries, or 8 MiB of entry data, never empty while there is an entry.

The answer is a [page](/efema/reference/protocol/#page), the head and epoch
those of step 2.

## Waiting

Nothing in a bucket wakes anyone. A wait reads each watched stream's record
and head once, and answers at once if any moved - by the
[relay's rule](/efema/reference/protocol/#waiting-get-v1wait). Then every five
seconds, until its time is up, it reads the record again and asks for the
next place - a `HEAD` of the batch at the head plus one - and reads the head
again only when something is there.

## The probe

Before its first write, and whenever it is asked for its limits, a client
creates `.efema-probe` with `If-None-Match: *`. Refused with `412`: the bucket
honours the condition. Created: it creates it once more, and if that is not
refused either, the bucket does not honour it, and the client writes nothing
to it. Refused as not allowed (`403 AccessDenied`): the client reads
`.efema-probe` (`GET`); answered - with the object, or `404 NoSuchKey` - the
credentials only read. A refused read is the answer instead: some services
refuse a wrong secret, or a bucket that is not there, with the same
`403 AccessDenied` as a write that is not allowed
([Services checked](/efema/guides/without-a-server/#services-checked)).

## Limits

A bucket announces the [limits](/efema/reference/protocol/#limits-get-v1limits)
of a relay with its operator's defaults, except that its space has no quota
(`quota` is the largest `uint`, 2⁶⁴ - 1) and nothing is counted (`used` is 0),
and no rate is held (`rate` is 2⁶⁴ - 1). `write` is what the probe found.

## On a WebDAV share

A share keeps the same things below the folder a client is pointed at: the
folder is the prefix. Two things a share does not do shape the rest. It has no
write that creates a file only if none is there and that two writers can never
both win: Apache's `mod_dav` takes `If-None-Match: *` and lets two uploads that
start together both succeed. And it lists a folder whole, with no way to ask
for the first name or for the names after one.

So a stream made on a share is in **layout 2**, and its record says so:

| Key | On a share |
| --- | --- |
| `.efema-probe` | a collection, holding the probe's line as `body` |
| `<stream>/stream` | a collection, holding the record as `body` |
| `<stream>/<id>/b/<14 digits>/<2>/<2>/<2>` | a collection, holding the [batch](#a-batch-on-a-share) as `body`: the twenty digits of a bucket's key, cut into folders |
| `<stream>/<id>/o/<batch key>/<first>` | an empty file, as in a bucket |
| `<stream>/c/<n>/` | [claim](#creating-an-object) `n` on the record, counted from 0 |
| `<stream>/<id>/c/<first, from nines>-<n>/` | claim `n` on the batch at `first` |
| `.efema-temp/<name>/` | a collection being filled, or thrown away; `<name>` is 32 random lowercase hexadecimal digits |

Every object that is created once is a **collection** under its key,
holding the object as the file `body`: filled where nothing reads, and moved
into place whole, by one writer at a time.

Position 1 is in `99999999999999/99/99/98`. Position 1234567 is
`99999999999998/76/54/32`. A folder of batches holds a hundred names at most,
except the first one, which gains a name for each million positions. The names
sort as a bucket's keys do, so the newest batch is found by going into the
first name of each folder: four listings in a stream of any length. A folder
with nothing in it is one that was made for a batch that never came, and the
next name is looked into instead.

A name in a folder of batches or offers that is not made of the digits `0` to
`9` and `a` to `f` is not efema's, and is passed over: systems that show a share
to people leave files of their own in the folders they open.

A stream that efema before 0.15 made on a share is in layout 1. Its batches are
right under `b/`, under a bucket's keys and in a bucket's form. It stays that
way, and is read and written so.

### A batch on a share

A share keeps nothing beside a file, so the batch says of itself what a bucket
says in the object's metadata, before anything else:

| Key | Field | Type | Meaning |
| --- | --- | --- | --- |
| 0 | `summary` | map | the summary, below |
| 1 | `previous` | link | the chain's link before the batch, as in a bucket |
| 2 | `batch` | [batch](/efema/reference/protocol/#batch) | the batch as its writer sent it, without `stream` |

The summary:

| Key | Field | Type | Meaning |
| --- | --- | --- | --- |
| 0 | `first` | uint | the position of the batch's first entry |
| 1 | `last` | uint | the position of its last |
| 2 | `epoch` | uint | its epoch |
| 3 | `link` | link | the link at its last entry |
| 4 | `key` | batch key | the batch key |

The keys are written in this order, so the first 16 KiB always hold the
summary, and of most batches everything: a client that wants to know where a
batch ends asks for `Range: bytes=0-16383`. A batch whose summary and entries
disagree is not read.

### Creating an object

To create an object under a key, a client:

1. **fills**: makes the collection `.efema-temp/<name>/` (`MKCOL`) and writes
   the object into it as `body` (`PUT`);
2. **claims the key**: makes the collection of claim 0 (`MKCOL`). `201`: the
   claim is its own. Otherwise another client has it, and this one waits: it
   asks, after a pause that grows, whether the key is taken (`PROPFIND`,
   `Depth: 0`) - then there is nothing more to do - and whether the next claim
   is open. If the next claim opens, it waits for that one's client in turn;
   if five seconds pass with neither, it makes the next claim itself. Claim
   `n` is waited for twice as long as the one before it, up to eighty seconds;
3. **clears the claims before its own**, if there are any: moves each
   collection it finds in them to a new name under `.efema-temp/`, and
   deletes it there. A move answered with a refusal is done if the collection
   is no longer where it was;
4. moves its filled collection into its claim, under the name it had;
5. **looks that the next claim is not open** (`PROPFIND`, `Depth: 0`: `404`).
   If it is, this client was passed: it starts again from 1. An answer that
   is neither `207` nor `404` says nothing, and the creation fails;
6. **moves the collection from its claim to the key** (`MOVE`, with
   `Destination` the key's collection and `Overwrite: F`). `201`: created.
   `412`: the key is taken. Any other answer, it makes the collections the key
   goes in that are missing and moves once more; answered with neither again,
   the key is taken if it is there, the client was passed if its collection
   has gone from the claim, and the creation failed if it has not;
7. deletes its collection if the key was taken by another.

A claim is never deleted, so its name is taken once: two clients cannot hold
the same one. After a request that failed with no answer nothing is deleted
either - it may still be under way.

A collection is made if the one it goes in is there; one that cannot be made
(`409`) has the one above it made first, up to the share's folder. The folder
the share's folder goes in is not made: it is `not_found`.

Nothing reads under `.efema-temp/` or `c/` but a client that creates the same
object. A client that stopped halfway leaves a collection there and nothing
else.

### Why the claims

A move alone decides on a server whose move is a file system's rename, or
that locks both its names: the second of two finds the name taken. Nextcloud
and ownCloud Infinite Scale look whether the name is free and move a moment
later, over whatever came there in between: two clients are both told that
they have the place, and the batch of one is gone. Both make a collection in
one step, and let one of many moves of a collection have it - and that is all
the steps above ask of a server. Nobody moves to a key before the claim is
theirs, and whoever takes a claim over first carries off what the last holder
could still have moved.
[ADR 0030](https://github.com/lacodda/efema/blob/main/docs/adr/0030-one-writer-at-a-time-on-a-share.md)
has the measurements.

efema before 0.15 moves to the key with no claim. It reads and writes streams in
layout 1 only, on servers whose move alone decides, and does so beside a newer
release.

### Requests

Every request carries the login in HTTP Basic authentication. A request
answered `423 Locked` is sent again after a pause that grows from 20 ms to
half a second, for twenty seconds: some servers hold a name for as long as a
request on it lasts, and refuse a second one with it before doing anything -
and with several devices at once a small server takes seconds for a request.

### What changes

- **A listing is a `PROPFIND`** of a collection with `Depth: 1`, asking for
  `resourcetype`. The names come in no order: the client sorts them. A
  collection that is not there (`404`) lists nothing.
- **Waiting** asks for the next place with a `GET` of its `body`.
- **The probe** is created twice by moving alone, with no claim. Moved twice:
  the share does not honour `Overwrite: F`, and nothing is written to it.
- **A login that only reads** is refused a write with `401`, `403` or `405` -
  Apache answers it with `401`, as it answers a wrong password. A `PROPFIND`
  of the share's folder with `Depth: 0` tells the two apart: answered `207`,
  the login reads and does not write (`forbidden`); else the refusal is what
  the folder's answer says.

## Related

- [Without a server](/efema/guides/without-a-server/) - syncing through a
  bucket, and what it costs.
- [Through a WebDAV share](/efema/guides/through-a-webdav-share/) - syncing
  through a share, and what it needs of its server.
- [Moving a stream](/efema/guides/moving-a-stream/) - from a relay into a
  bucket, or back.
- [Protocol](/efema/reference/protocol/) - the batches, pages and cursors
  stored here.
