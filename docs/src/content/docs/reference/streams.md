---
title: streams
description: List the streams a relay keeps, or the entries of one - positions, epochs and sizes, never contents - and remove a stream.
---

```console
$ efema-server streams [SPACE/NAME] [--data <DIR>]
$ efema-server streams remove <SPACE/NAME> [--yes] [--data <DIR>]
```

Reads the relay's database and prints what it keeps. Safe while the relay is
serving: it opens the database read-only and changes nothing - and on a
directory with no relay in it, it says so instead of creating one. Only
[`remove`](#remove) changes anything.

## Every stream

```console
$ efema-server streams --data ./relay
STREAM        ID        EPOCH  ENTRIES       SIZE  UPDATED (UTC)
home/notes    11c3cd7e  1            3    1.7 KiB  2026-10-08 18:36
home/photos   6964d409  2            3  144.0 KiB  2026-10-08 18:36
work/notes    a1f03e52  1            1      640 B  2026-10-08 18:40
```

| Column | Meaning |
| --- | --- |
| `STREAM` | the stream's space and name, `<space>/<name>`: two spaces may each have a stream of the same name |
| `ID` | the first eight hex digits of its identity, which changes only if the stream is started over |
| `EPOCH` | the stream's current epoch |
| `ENTRIES` | its last position - the number of entries, since positions start at 1 and have no gaps |
| `SIZE` | the entries' data, without the relay's own bookkeeping |
| `UPDATED (UTC)` | when its last batch was written |

## One stream

```console
$ efema-server streams home/notes --data ./relay
SEQ  EPOCH   SIZE  HASH
  1  1      640 B  0d72a730
  2  1      560 B  19cdc65a
  3  1      512 B  235f28b7
```

One line per entry: its position, the epoch it was written in, its size and the
first eight hex digits of its link in the stream's chain.

There is no option to show an entry's contents, and there will not be one. An
entry is opaque to the relay, and so to its listing.

## `remove`

```console
$ efema-server streams remove home/photos --data ./relay
error: nothing is removed yet: home/photos (id 6964d409, 3 entries, 144.0 KiB), last written 2026-10-08 18:36 UTC, would be gone for good. Its devices keep what they have read and lose what they have not. To remove it, run this again with --yes
$ efema-server streams remove home/photos --yes --data ./relay
Removed home/photos (id 6964d409, 3 entries, 144.0 KiB).
```

Removes a stream with everything written to it: its entries, the relay's
record of its batches, and its name. In one transaction - it goes whole or
stays whole - and on a running relay as on a stopped one: the next request for
it is told there is no such stream. Without `--yes` it says what would go and
exits with `1`. What it cannot do is bring the stream back; only a
[backup](/efema/guides/backups/) does.

[Removing a stream](/efema/guides/removing-a-stream/) has when to do it, what
each device sees, and when the room is free.

## Options

| Option | Default | Meaning |
| --- | --- | --- |
| `SPACE/NAME` | none | show this stream's entries instead of the list of streams; for `remove`, the stream to remove |
| `--yes` | off | `remove`: do it, instead of saying what would go |
| `--data <DIR>` | the local data directory | the relay to look at - see [Commands](/efema/reference/commands/#the-data-directory) |

## Related

- [`serve`](/efema/reference/serve/) - the relay this looks at.
- [`keys`](/efema/reference/keys/) - the keys that open its spaces.
- [Removing a stream](/efema/guides/removing-a-stream/) - what is lost, and
  what each device does then.
- [Streams and cursors](/efema/concepts/streams-and-cursors/) - what positions,
  epochs and links are.
