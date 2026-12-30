---
title: Removing a stream
description: Remove a stream from a relay for good - when to, what is lost, what each device sees afterwards, and when the room is free.
---

A stream only grows, and its devices cannot delete it. Its operator can: a
stream left over from a trial, one whose app nobody uses any more, one that
[leaked its passphrase](/efema/guides/when-something-goes-wrong/#the-passphrase-leaked)
and was started anew elsewhere, or one that
[moved](/efema/guides/moving-a-stream/).

## Remove it

Look first, then say yes:

```console
$ efema-server streams --data ./relay
STREAM        ID        EPOCH  ENTRIES       SIZE  UPDATED (UTC)
home/notes    11c3cd7e  1            3    1.7 KiB  2026-10-08 18:36
home/trial    6964d409  2            3  144.0 KiB  2026-10-08 18:36
$ efema-server streams remove home/trial --yes --data ./relay
Removed home/trial (id 6964d409, 3 entries, 144.0 KiB).
```

The relay may be running. One that runs
[as a service](/efema/guides/on-a-server/) has its database to itself: run the
command as its user.

```console
$ sudo -u efema efema-server streams remove home/trial --yes --data /var/lib/efema
```

## What is lost

Every entry, and with them the locks of the stream's key: neither the
passphrase nor `Secret::Key` opens anything afterwards, because there is
nothing left to open. **What a device has read already is the app's own data
and stays on the device.** What only the relay had is gone - an entry written
by a phone that a laptop has not pulled yet will never reach the laptop.

So before removing a stream that is still in use, let every device sync, or
[copy it](/efema/guides/moving-a-stream/) somewhere.

## What a device sees

A device that knew the stream does not write into what comes after it, and
does not make the stream again by itself:

| When | It gets |
| --- | --- |
| the name is free | `Error::StreamGone` on the next `pull`, `push` or `send` |
| another device has begun a stream under the name | `Error::StreamReplaced` |

What it pushed waits on the device meanwhile, sealed for the stream that went,
and gets into no other. `State::forget(&stream)` drops that together with the
cursor; opening the stream then joins the new one, or begins it, and the app
sends what its own data has.

A device asleep in `wait` hears of it when that wait ends, a minute later at
most.

The new stream has an identity of its own, and begins in whichever epoch its
first writer writes: the one that went holds nothing back.

## When the room is free

The space's quota gets the stream's size back at once. The database file does
not shrink: the room inside it is used by what is written next. To give it back
to the disk, stop the relay and let SQLite rewrite the file - it needs as much
free space again as the file will take:

```console
$ sqlite3 /var/lib/efema/relay.sqlite3 "VACUUM"
```

Removing a stream of several gigabytes takes a while, and holds back writes to
the relay's other streams. A push that comes meanwhile may be refused; it waits
on its device and goes with the next `send`.

## In a bucket or on a share

There is no relay to ask, and nothing of efema deletes there: a stream is a
folder of its own. Stop its devices and delete `<prefix>/<stream>/` with the
service's own tools ([the layout](/efema/reference/bucket/)). Devices that come
back see what they see on a relay.

On a share, a new stream under the old name takes a few seconds more to begin:
its record's place was [claimed](/efema/reference/bucket/#on-a-webdav-share)
once, and the first device waits for whoever claimed it. Delete
`.efema-claims/` as well, while no device writes to the share, and it begins at
once.

## Related

- [`streams`](/efema/reference/streams/#remove) - the command.
- [When something goes wrong](/efema/guides/when-something-goes-wrong/) - what
  else changes under a device, and what to do about it.
- [Backups](/efema/guides/backups/) - the only way back.
- [ADR 0028](https://github.com/lacodda/efema/blob/main/docs/adr/0028-a-stream-is-removed-whole-by-the-operator.md) -
  why the operator removes a stream, and a device does not.
