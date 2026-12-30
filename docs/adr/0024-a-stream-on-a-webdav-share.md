# ADR 0024: A stream on a WebDAV share, kept in order by moving a filled folder onto a free name

- Status: accepted; the move alone, corrected by [ADR 0030](0030-one-writer-at-a-time-on-a-share.md)
- Date: 2026-12-02

## Context

A WebDAV share - a NAS, a hosted drive, an Apache with `mod_dav` - is a
place many people already have, with no server of their own to run. A
stream kept on one needs what a stream kept in a bucket needs (ADR 0020): a
write that creates something only if nothing is there, and that two writers
can never both win. Every batch is created under its first position that
way, so two devices can never put two batches in one place.

S3 promises that of `PUT` with `If-None-Match: *`. WebDAV promises nothing of
the kind - RFC 4918 lets a server honour `If-None-Match` on `PUT`, and says
nothing of how it holds under concurrent requests. The plan was to use it
anyway and check it with the probe, as for a bucket. Tried against Apache's
`mod_dav`: sixteen `PUT`s of one new file with `If-None-Match: *`, started
together, were answered `201 Created` eleven, three and four times in three
runs. Apache checks the condition when a request arrives and writes the file
when its body has; between the two, any number of uploads pass the same
check. The probe would not see it - it creates one object twice, one after
the other - and a stream on such a share would lose a batch now and then,
without a word.

What Apache does in one step is what its file system does in one step:
`mkdir` and `rename`. `MKCOL` of one name and `MOVE` of a collection onto one
name with `Overwrite: F`, sixteen at once, had exactly one winner every time.
A file system's rename never puts a directory where one with something in it
stands.

## Decision

**On a share, each object that is created once - the probe, a stream's
record, a batch - is a collection under its key, holding the object as the
file `body`. It is filled in a collection of its own under `.efema-temp/`,
where nothing reads, and moved into place whole with `MOVE` and
`Overwrite: F`.** The move is the claim and the write together: a place is
either free or holds a whole object, never a claimed place with nothing in
it. The offers are plain files on a share, as in a bucket.

The layout stays number 1. Keys, bodies, offers and the order of an append
are a bucket's; the share's form only adds the `/body` level, and the
reference page describes both. A share keeps no metadata, so what a bucket
keeps in an object's headers - a batch's last position, epoch, link and key
- is read from its body.

The rest follows from what WebDAV lacks:

- **A listing is a `PROPFIND` of depth 1**, sorted by the client - a share
  lists a folder whole, in no order - and cut there to what a bucket's
  listing would return. A listing grows with the stream, so a device that
  knows the newest batch looks for the next one by name instead (this
  shortcut serves the bucket too).
- **A lost race is checked, not read from a status code.** Servers answer it
  differently: Apache answers a `MKCOL` that lost to another with `403`, a
  move that lost the rename with `500`, a move into a folder that is not
  there with `500` too. After any answer that is neither success nor `412`,
  the client makes what is missing and moves once more; then it looks for
  the object with a `GET`.
- **A `423 Locked` is sent again**, after a pause that grows, for a few
  seconds - for twenty since 0.15: eight devices writing at once held a
  Nextcloud's names for longer than three. Go's `x/net/webdav`, under `rclone serve webdav`, holds a name
  while a request on it lasts and refuses a second one with `423` before
  doing anything.
- **The login is HTTP Basic**, a user and a password with every request, as
  every share takes it.
- **A login that reads and does not write** is told from a wrong one by a
  `PROPFIND` of the folder: Apache answers both writes with `401`.

**One engine keeps the order for both.** The rules of an append, a read and
a wait - the record, the head, the offers, the places, the probe - are
written once, over a store that knows how to get, glance at, create and
list. `Bucket` and `WebDav` are that engine over S3 and over WebDAV; a test
of the order in a bucket is a test of the order on a share.

## Alternatives

- **`PUT` with `If-None-Match: *`, checked by the probe** - the plan. Lost
  batches on Apache, the most common server there is, and a probe cannot
  see a race.
- **`MKCOL` as the claim, then the body.** As atomic as the move, and the
  place is taken before it holds anything: a reader finds a claimed place
  with no batch in it, and a writer that stops between the two leaves the
  place so for good - the stream cannot go on past it.
- **`LOCK`.** Advisory, optional (`mod_dav` needs a lock database for it),
  and a writer that dies holding a lock stops every other until the lock
  times out.
- **A layout 2 for shares.** Nothing in the bucket's layout is wrong for a
  share; a second number would make a stream moved between the two a
  conversion instead of a copy.
- **Accept the race, and repair forks on read.** A batch lost in a race was
  answered as written: the device that sent it forgets it, and nothing
  repairs what no one knows is missing.

## Consequences

- `efema::WebDav::new(url, user, password)` is the third transport. A
  stream moves between a relay, a bucket and a share with `efema::copy`, each
  batch in its place.
- The order holds on a share whose server refuses a move onto a taken name
  even when two moves meet - any server that maps WebDAV onto a file system
  with its rename. The probe catches a server that moves onto a taken name
  outright, not one that checks and moves later without a lock between the
  two; such a server should be tried with `tests/webdav.rs` before a stream
  lives on it.
- Checked in CI on every change against two servers written apart: Apache's
  `mod_dav`, with a second login that only reads, and `rclone serve webdav`.
- A share's listing grows with the stream - some 250 bytes a batch from
  Apache - where a bucket's listing asks for one key. A device that follows
  a stream seldom lists it; one that joins a long stream reads the whole
  list once.
- The password crosses the network in every request, inside HTTPS - unlike
  a bucket's secret, which never does. App passwords, where a share hands
  them out, keep the account's own out of it.
- A share holds a folder under `.efema-temp/` for every write a device
  stopped halfway through. Nothing reads them, and nothing removes them.
