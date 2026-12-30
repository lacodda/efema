# ADR 0028: A stream is removed whole, by the operator

- Status: accepted
- Date: 2026-12-30

## Context

ADR 0006 has the schema refuse to delete an entry, and nothing in efema removed
a stream. A stream from a trial, one that moved, one whose passphrase leaked
stayed for good and took from its space's quota. The only way out was to start
the whole relay over, which takes everybody's streams with it.

## Decision

- **`efema-server streams remove <space>/<name>`**, on a running relay as on a
  stopped one. Without `--yes` it says what would go and does nothing.
- **Not in the protocol.** Whoever holds an access key writes to a stream; that
  key is on every device, a lost phone included. A request that destroys what
  the other devices have not read yet does not belong to it. The operator has
  the machine, and could always delete the file.
- **Whole or not at all, and the schema says so.** The rule of ADR 0006 is
  narrowed, not lifted: an entry or a batch still cannot be deleted while its
  stream is there. Deleting the stream's row takes them with it, by a trigger,
  in one statement. No code can leave a stream with a piece missing.
- **What is removed is what was looked at.** The command removes the stream by
  its identity, so one started over in between stays.
- **The name is free, and the identity does not come back.** The next writer
  begins a stream with new sixteen random bytes. A cursor, or a batch waiting
  on a device, names the old one and is refused: `stream_not_found`, then
  `stream_replaced`. Both refusals are as old as the protocol; no device needs
  an update.
- **Each wait begins from the database.** The relay kept the heads of streams
  in memory and trusted them, since every change went through it. A removal
  comes from another process, so a wait now looks before it sleeps. One already
  asleep runs out as usual.

## Alternatives considered

- **Marking the stream as removed, and answering with a refusal of its own.**
  It would tell a device "removed" instead of "gone". It also keeps a name taken
  that the operator wants free, and asks every client for a new code.
- **An option of `serve`, or a request with an operator's key.** A way in from
  the network that destroys data, for something done once a year from a shell.
- **Shrinking the file along with it** (`VACUUM`). It needs the relay stopped
  and as much disk again. The guide has the one line it takes.

## Consequences

- A large stream is deleted under the write lock. Writes to other streams wait
  up to five seconds and are then refused; they stay on their devices.
- The database is at schema 5. A release before this one refuses to open it, as
  with every migration.
- Retention - cutting a stream at a snapshot - still needs a rule of its own.
