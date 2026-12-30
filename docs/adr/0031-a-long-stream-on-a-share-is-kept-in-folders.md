# ADR 0031: A long stream on a share is kept in folders, and a batch starts with its summary

- Status: accepted
- Date: 2026-12-30
- Builds on: [ADR 0024](0024-a-stream-on-a-webdav-share.md),
  [ADR 0030](0030-one-writer-at-a-time-on-a-share.md)

## Context

A bucket's layout puts the batches side by side, under keys that sort the newest
first, and a listing of one key finds the head. WebDAV has no such listing: a
folder comes whole, in no order. ADR 0024 kept the bucket's layout anyway and
wrote down the price. This is the price, measured on Apache with a proxy
counting the bytes:

| Batches in the stream | A device starts, nothing new | It takes |
| --- | --- | --- |
| 1 000 | 277 KB | 9 ms |
| 10 000 | 2.8 MB | 77 ms |
| 100 000 | 27.6 MB | 781 ms |

That is on one machine. Over a phone's network 27.6 MB is a minute and a part of
somebody's data plan, each time the app starts. A device that writes after
others wrote paid it as well, and so did a wait's first look.

The second price does not show in the table. A share keeps no metadata, so the
newest batch was read whole to learn where it ends: up to 16 MB for one that
holds a large file.

## Decision

**Streams made on a share are in layout 2. Buckets stay in layout 1.**

- **The batches lie in folders cut from the same twenty digits**, 14, 2, 2 and
  2. A folder holds a hundred names at most, and the first level gains a name
  for each million positions. The names still sort the newest first, so the
  newest batch is in the first folder of the first folder, and so on: four
  listings of at most 25 KB each, usually far less.
- **A batch starts with its summary** - first and last position, epoch, link and
  batch key, what a bucket has in the object's metadata. A device asks for the
  first 16 KiB. That is all of most batches and the summary of any. A server
  that knows no ranges sends the batch whole, as before.
- **A device that knows a batch looks at up to four places after it before it
  lists**, where it looked at one. Up to three batches behind, it does not list
  at all. This holds in both layouts, and saves a bucket its dearer request.
- **The claims of ADR 0030 are in the stream's folder**, so a stream deleted from
  the share takes everything of its own along.
- **A stream stays in the layout it was made in.** Its record names it. A stream
  that 0.14 made on a share is read and written as it was, by both releases.
  0.14 does not read a new one and says to update.

The same measurement in layout 2:

| Batches in the stream | A device starts, nothing new | It takes |
| --- | --- | --- |
| 1 000 | 6.6 KB | 4.5 ms |
| 10 000 | 4.1 KB | 4.5 ms |
| 100 000 | 6.6 KB | 4.5 ms |

A write takes 8.8 ms where it took 7.8: a request makes the folder of the offer
before it is needed. The time does not grow with the stream in either layout.

**Where a request is slow, a short stream pays for the long one.** A start is
six requests, one after another, where it was three. On the servers that take
tens of milliseconds for each:

| Batches | ownCloud, layout 1 | ownCloud, layout 2 | Nextcloud, layout 1 | Nextcloud, layout 2 |
| --- | --- | --- | --- | --- |
| 200 | 57 KB, 127 ms | 10 KB, 343 ms | 60 KB, 126 ms | 12 KB, 359 ms |
| 1 000 | 268 KB, 155 ms | 12 KB, 329 ms | 282 KB, 127 ms | 14 KB, 348 ms |
| 3 000 | 796 KB, 230 ms | 18 KB, 398 ms | 836 KB, 185 ms | 20 KB, 371 ms |

Read the times with care: the layouts were measured on two runners, and the
second took about 1.6 times as long for a bare request (46 ms and 28 on
ownCloud, 53 and 31 on Nextcloud). On one machine a start costs about a tenth of
a second more than it did, and a write - 0.6 to 0.7 s there - what it did.

That is once per start of the app: the device looks for the next batch by its
name after that. A tenth of a second is worth not having a start that grows
without end, and the format is the part that cannot be changed later. How a
device finds its place at the start can be: see below.

## Alternatives

- **A file that names the newest batch.** One more thing to write at each batch,
  and it can lag behind, so nobody can trust it without looking further. It
  would also be the one file every writer writes over.
- **A device that remembers the newest batch between runs, instead of this.** It
  helps the device that has been there and not the one that joins, or that was
  away for a week. Beside this it is worth having - a start with nothing new
  would be two requests rather than six - and it touches nothing on the share,
  so it can come at any time.
- **Asking the server to search** (`SEARCH`, `Depth: 0` with a filter). Optional
  in WebDAV, and Apache and rclone have neither.
- **Folders of a thousand** (14, 3 and 3). One request less, and up to 250 KB in
  each of the others.
- **Moving old streams over.** A device of an older release would lose its stream
  halfway. The old layout costs what it cost, and
  [`mini-vault copy`](https://lacodda.github.io/efema/guides/moving-a-stream/)
  shows how an app moves a stream into the new one.

## Consequences

- The format has one more part with a version of its own, and vectors:
  `[share-keys]` and `[share-batch]`, written by the second implementation.
- What a share holds is no longer a bucket's keys as folders. Copying files from
  one to the other by hand does not give a stream; copying the stream does.
- The offers and the claims stay side by side. Nothing lists the claims, a
  batch's offers have a folder of their own, and on none of the four servers
  does a write take longer as they grow in number.
- Nextcloud and ownCloud need efema 0.15 on every device. They did already: 0.14
  could not begin a stream there.
