---
title: Adding a device
description: Bring a second device into a stream with one line of text or a QR code - the relay's address, an access key and the stream's name - and the passphrase typed by the person.
---

A new device needs four things to join a stream: where it is, what lets a
device in there, the stream's name, and the passphrase. The first three are an
address and some seventy random characters: nobody types those on a phone. An
**invitation** carries them as one line, which a device that syncs already
shows and the new one reads:

```text
EFEMA:1:UQAACALFNZXXIZLTAJ4BQ2DUORYHGORPF5ZXS3TDFZSXQYLNOBWGKLTDN5WQGWBALJNFUWS2LJNFUWS2LJNFUWS2LJNFUWS2LJNFUWS2LJNFUWS2LJNJBGOUPQ
```

**The passphrase is not in it.** The person types it on the new device. Whoever
finds an invitation can reach the stream's sealed entries, and opens none of
them.

## In an app

On the device that syncs already:

```rust
let invite = efema::Invite::to_relay("notes".parse()?, "https://sync.example.com", key);
app.show_qr_code(&invite.expose());
```

On the new one, with what the camera read or the person pasted:

```rust
let invite: efema::Invite = text.parse()?;
if !app.ask(format!("Sync {} with {}?", invite.stream(), invite.place().url())) {
    return Ok(());
}
match invite.place() {
    efema::Place::Relay { url, key, .. } => {
        let relay = efema::Relay::new(url, key.clone())?;
        // Client::open(relay, &state, invite.stream().clone(), epoch, passphrase)
    }
    efema::Place::Bucket { url, region, prefix, id, secret, .. } => { /* Bucket::new, within */ }
    efema::Place::WebDav { url, user, password, .. } => { /* WebDav::new */ }
    _ => return Err("this app does not sync there".into()),
}
```

Then the device keeps the key as it keeps any other it was given, and the
invitation is not needed again.

**Show the address before going there.** An invitation from a stranger leads to
the stranger's relay, and a device that joined it would write to it what the
person types from then on - sealed under the same passphrase as their own
stream, if they use one for both.

## A code to scan

The line is capital letters, digits and `:`, which a QR code packs tighter than
other text: an invitation to a relay like the one above is a code of 41 modules a
side, at the usual error correction. Any QR library draws it; efema has none.
Give the library the line as it is, not in lower case.

When there is no camera, the line goes by whatever way the person trusts with a
password. Reading it back does not mind small letters, spaces and line breaks.

## What the new device is told

| `InviteError` | What happened | What to say |
| --- | --- | --- |
| `NotAnInvite` | it is something else: a link, a key, another app's code | nothing was scanned that this app knows |
| `Damaged` | it is cut short, or a letter went wrong | copy or scan it again |
| `Newer` | a newer version of the format, or a kind of place this version does not know | update the app |
| `Malformed` | it is whole, and does not say where a stream is | ask for another |

None of these repeats what was read, so an error can go to a log: what was
pasted may have been a key.

## A key of its own

The invitation carries whichever key the app puts in it. The app's own is the
one at hand; then both devices share a key, and revoking it for a lost phone
takes the laptop's away too. Where that matters, the operator hands out one for
the new device, and the app puts that one in:

```console
$ efema-server keys add home write --label phone --data ./relay
```

A key that [reads and does not write](/efema/reference/keys/) makes an
invitation to a device that only follows.

A bucket or a share has no keys of its own to hand out: the invitation carries
the credentials this device has. Not
[temporary ones](/efema/guides/temporary-credentials/), which would run out on
the new device with nothing there to ask for the next.

## With the example app

`mini-vault invite` prints the line, and `join` reads it from standard input or
`MINI_VAULT_INVITE` - not from the command line, where every process of the
machine could read it. It opens the stream before it keeps anything, so a wrong
passphrase is said at once:

```console
$ mini-vault --relay http://127.0.0.1:2451 invite > invitation.txt
$ mini-vault --state ./phone-state join < invitation.txt
joined vault at http://127.0.0.1:2451: its files come with the first sync
$ mini-vault --folder ./phone --state ./phone-state sync --once
applied 3 change(s), sent 0
```

From then on the phone needs neither the address nor the key: `join` left the
invitation in its state directory. That is enough for an example. An app keeps
the key where the system keeps secrets.

## Related

- [Invitation](/efema/reference/invitation/) - the bytes, for a client in
  another language.
- [`keys`](/efema/reference/keys/) - handing out and revoking keys.
- [Syncing an app](/efema/guides/syncing-an-app/) - what comes after joining.
- [ADR 0029](https://github.com/lacodda/efema/blob/main/docs/adr/0029-an-invitation-is-one-line-and-a-part-of-the-format.md) -
  why it is one line, and why the passphrase is not in it.
