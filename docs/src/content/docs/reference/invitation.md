---
title: Invitation
description: The line one device gives another so that it can join a stream - its text form, the fields it holds, the check at its end, and what a reader does with one it does not know.
---

An invitation says where a stream is, what lets a device in there, and the
stream's name. It is the only text of efema that carries an access key or
credentials together with an address, so it is a secret like they are. The
[passphrase](/efema/concepts/sealing/) is not in it and has no field.
[Adding a device](/efema/guides/adding-a-device/) has how an app uses one.

```text
EFEMA:1:UQAACALFNZXXIZLTAJ4BQ2DUORYHGORPF5ZXS3TDFZSXQYLNOBWGKLTDN5WQGWBALJNFUWS2LJNFUWS2LJNFUWS2LJNFUWS2LJNFUWS2LJNFUWS2LJNJBGOUPQ
```

## The text

```text
"EFEMA:" version ":" base32(message || check)

message = a CBOR map, below
check   = the first 4 bytes of SHA-256("efema/invite/v1" || message)
```

- **`version`** is a decimal number, <!-- INVITE_VERSION -->`1`. It stands
  outside of everything the version may change.
- **Base32** is RFC 4648's, `A` to `Z` and `2` to `7`, without padding. The
  bits left over in the last letter are zeros.
- A writer writes capital letters. A reader takes small ones too, and passes
  over white space anywhere.

The check finds a line cut short or mistyped. It is no signature: whoever
writes an invitation writes a check that fits.

## The message

A CBOR map ([RFC 8949](https://www.rfc-editor.org/rfc/rfc8949)) with integer
keys, encoded as the [protocol](/efema/reference/protocol/) encodes its own:

| Key | Type | For | What it is |
| --- | --- | --- | --- |
| `0` | uint | every place | the kind of place: `1` a relay, `2` a bucket, `3` a WebDAV share |
| `1` | text | every place | the stream's name |
| `2` | text | every place | the address: of the relay, the bucket, or the share's folder |
| `3` | bytes, 32 | a relay | the access key: the bytes its 64 hexadecimal digits spell |
| `4` | text | a bucket, a share | the access key's id, or the user |
| `5` | text | a bucket, a share | the access key's secret, or the password |
| `6` | text | a bucket | its region |
| `7` | text, optional | a bucket | the prefix the stream is under; left out at the bucket's root |

## What a reader refuses

| The text | The efema client says |
| --- | --- |
| does not start with `EFEMA:`, in either case | `InviteError::NotAnInvite` |
| has no version, or version `0`; is not base32; does not end in its check | `InviteError::Damaged` |
| has a higher version than it reads, whatever comes after | `InviteError::Newer` |
| has a kind of place it does not know | `InviteError::Newer` |
| ends in its check, and lacks a field its place needs, or the name is no stream's | `InviteError::Malformed` |

A key it does not know in the map is passed over: a field added later takes an
unused number, and a new kind of place takes the next. Anything else is
version 2 ([Format](/efema/reference/format/#what-may-change-within-a-version)).

The [vectors](/efema/format-vectors.txt) have an invitation to each kind of
place, under `[invite]`.
