# ADR 0029: An invitation is one line, and a part of the format

- Status: accepted
- Date: 2026-12-30

## Context

A device joins a stream with an address, an access key of 70 characters, a
stream's name and a passphrase. On a laptop the first three are pasted into a
configuration. On a phone they are typed, which nobody does. Each app would come
up with a code of its own to show and scan, and two apps on one stream - a
desktop app and somebody else's phone app - could not read each other's.

## Decision

- **`efema::Invite`: the place, the access and the stream's name as one line of
  text.** All three kinds of place, relay, bucket and share: the need is the
  same.
- **The passphrase is not in it, and has no field.** An invitation lies in a chat
  or on a photo of a screen for years. With it one reaches ciphertext; without
  the passphrase that is all. An app that put the key of the stream beside it
  would hand over everything with one picture.
- **A part of the format, version 1,** with a page, vectors by the second
  implementation, and the rules of ADR 0021. The version stands in the clear,
  before anything encoded, so a reader recognizes a newer one whatever it
  changed. It answers with an error of its own, `InviteError`:
  `Error::NewerFormat` names a stream, and here there is none yet.
- **`EFEMA:`, a number, and base32 in capitals.** A QR code stores these in its
  alphanumeric mode, eleven bits for two characters. Base64 and hexadecimal in
  small letters fall to a byte each. Read back in either case, with white space
  passed over, since chats and people add it.
- **Four bytes of SHA-256 at the end.** A QR code corrects itself, a pasted line
  does not. A line cut short is the usual accident, and "copy it again" is a
  better answer than "access refused".
- **No way to print one by accident.** `expose()` as with an access key, no
  `Display`, `Debug` without the secrets, errors that do not repeat the text.

## Alternatives considered

- **A URL**, `https://sync.example.com/join#...`. A phone's camera would open it
  in a browser. The relay would have to serve a page, and a bucket has none; the
  secret would stay in the browser's history. An app that wants a link wraps the
  line in one of its own.
- **A one-time code the relay exchanges for a key.** Nothing lasting would be in
  the picture. But the relay would hand out keys over the network, which today
  only its operator does from a shell, and a bucket and a share have nobody to
  ask. An invitation with a key made for the device is revoked by itself.
- **Temporary credentials of a bucket.** The new device would have no provider to
  ask for the next ones, and stop within the hour.
- **The stream's identity in the invitation**, for the new device to check that it
  joined the right one. A field can be added later under an unused number, once
  something needs it.

## Consequences

- An invitation that leaks lets a stranger read ciphertext and, if the key
  writes, fill the space or add entries every device refuses. The remedy is the
  key's: revoke it.
- The app shows the address before joining. The library cannot: it does not know
  who is asking.
- The new device reads it with a camera, and efema has neither a QR reader nor a
  writer.
