# ADR 0030: One writer at a time takes a place on a share

- Status: accepted
- Date: 2026-12-30
- Corrects: [ADR 0024](0024-a-stream-on-a-webdav-share.md), which held every
  share to the move alone

## Context

ADR 0024 puts an object on a share by filling a folder and moving it onto its
key with `MOVE` and `Overwrite: F`. On a file system that is a rename, and one
of two writers wins. ADR 0024 left open what a server does that keeps its files
another way, and the guide told people to try theirs with our tests. The shares
people have are mostly such servers, so we tried them: six writers at one name,
with starts up to 60 ms apart, for four minutes a question.

| | Apache 2.4 | rclone | Nextcloud 35.0.4 | ownCloud Infinite Scale |
| --- | --- | --- | --- | --- |
| Rounds where two or more were told their `MOVE` onto one free name was done | 0 of 3719 | 0 of 3613 | 0 of 521 | **19 of 351**, in 12 of them all six |
| Rounds where no `MOVE` was done | 0 | 0 | 182 | 0 |
| Rounds where two or more made one folder (`MKCOL`) | 0 of 5087 | most: it says `201` of a folder that is there | 0 of 2123 | 0 of 1250 |
| Rounds where two or more moved one folder away | 0 of 3891 | 0 of 2995 | 0 of 491 | 0 of 361 |

Two writers who are both told `201` have both forgotten their batch, and one of
the two batches is gone: on ownCloud, our test of eight devices writing at once
lost entries in one run of three. Nextcloud showed no such round, but its source has
the same gap: it looks at the target, locks it later, and removes what it
finds there before the rename. The probe creates one object twice in a row, so
it sees none of this.

What holds on all four is that one folder, moved by many, goes with one of
them. On all but rclone, making a folder has one winner too - and rclone locks
both names of a move, so there the move alone decides.

## Decision

**A writer moves to a key only while it holds the newest claim on it, and
from inside that claim.**

1. It fills its folder under `.efema-temp/`, as before.
2. It makes the folder of claim 0 on the key, in the stream's own folder. If it
   is there already, it waits for the key to be taken; if that does not happen
   in five seconds, it makes claim 1, and so on.
3. Holding a claim later than the first, it moves whatever lies in the earlier
   ones out of them.
4. It moves its folder into its claim, looks that the next claim is not there,
   and moves the folder from the claim to the key.

Two moves to one key never meet. A holder that was passed either had its folder
in its claim before the next one was opened - then the folder was carried off,
or its move was done first and the key is taken - or it puts the folder there
later, and sees the next claim before it moves. The waiting only decides how
soon a writer that went away is passed. A clock that is wrong, or a phone that
slept for a day between two requests, costs time and never a batch.

**One way for every server, and no setting for which one it is.** A setting
would be wrong exactly where it matters, in the hands of someone who does not
know what their hosted drive runs.

**An answer that says neither yes nor no stops the write.** The next claim is
"not there" on a `404` alone. After a request that failed with no answer
nothing is deleted: a server empties a folder before it takes it away, and a
move still under way would carry an empty one into place.

**A claim lies in its stream's folder**, under a name made from the object's
key, so a stream that is deleted takes its claims along. The names are in the
format's vectors, since writers have to agree on them. A reader sees nothing of
them, and streams in layout 1 are written the same way.

## Alternatives

- **Refuse such servers.** The probe cannot see the race, so they would have to
  be known by name, and Nextcloud is the share most people have.
- **Leave it to the user, as before.** Running our tests against a hosted drive
  is not something a user of an app does, and what they would lose is silent.
- **`LOCK`.** Optional, and a holder that dies locks everyone out until a
  timeout the server picks.
- **`MKCOL` of the place itself.** Refused in ADR 0024 for what it leaves
  behind: a place taken with nothing in it, which a stream cannot go past.
- **A claim that is freed and taken again.** A writer that slept through its
  claim could not tell its own from the next one's. Numbers that are used once
  need no clock and no lease.
- **Look at the key after the move, and compare.** The first of two sees its
  own batch there, reports it written, and the second replaces it a moment
  later.

## Consequences

- A write of one batch takes six requests to get into place, where it took
  three.
- A share holds one empty folder more for each object. efema does not delete
  them.
- A writer that dies between its claim and its move holds the others up for
  five seconds, once, at that place.
- efema 0.14 and older moves with no claim, and beside it a new release is only
  as safe as the server's move. That is safe wherever 0.14 writes at all: on
  Nextcloud and ownCloud it could not begin a stream, since both refuse an offer
  put into a folder that is not there otherwise than Apache does, and 0.14 took
  only Apache's refusal for a reason to make the folder.
- CI runs every test of the share, and the first sync, against Apache, rclone,
  Nextcloud and ownCloud Infinite Scale on every change. A stand inside the
  crate moves as the last two do, and holds a request at the worst moment.
- A server that lets two move one folder, or that shows a write late to the
  reads after it, is still not a place for a stream. None of the four does.
