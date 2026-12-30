//! An invitation: where a stream is and what opens the way to it, as one
//! line of text for another device.
//!
//! The text is `EFEMA:1:` and base32: a QR code has a denser mode for capital
//! letters and digits, a messenger does not touch them, and either case reads
//! back. What it holds is CBOR with small integer keys, like every message of
//! the protocol, and four bytes of a hash that a line cut short or mistyped
//! does not match. The number is the format's version, outside of all of it,
//! so a newer one is recognized whatever else has changed.

use std::fmt;

use efema_proto::{AccessKey, StreamName, wire};
use minicbor::{Decode, Encode};
use sha2::{Digest, Sha256};

/// What every invitation starts with, before its version.
const SCHEME: &str = "EFEMA:";

/// The version of the format this library writes and reads.
const VERSION: u32 = 1;

/// Domain separation for the check at an invitation's end: no other SHA-256
/// input in efema starts with these bytes.
const DOMAIN: &[u8] = b"efema/invite/v1";

/// How many bytes of the hash an invitation ends with.
const CHECK_LEN: usize = 4;

/// Base32's alphabet (RFC 4648).
const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// The kinds of place a stream may be in, by their numbers in the format.
const RELAY: u8 = 1;
const BUCKET: u8 = 2;
const WEBDAV: u8 = 3;

/// What one device gives another so that it can join a stream: the place the
/// stream is in, what the place asks for before it lets a device in, and the
/// stream's name - as one line of text.
///
/// An app shows [`expose`](Invite::expose) as a QR code or a line to copy, and
/// the other device reads it back with [`parse`](str::parse). The person then
/// types the passphrase and nothing else: **it is not in the invitation, and
/// whoever finds one can reach the stream's sealed entries but not open
/// them.** They can write to it, or fill the space, if the access in it
/// writes - so an invitation is a secret, shown to a person and kept out of
/// logs. There is no `Display`, and `Debug` leaves the secrets out.
///
/// Before joining, show the person [`Place::url`]: an invitation from a
/// stranger leads where the stranger wants.
///
/// ```
/// use efema::{AccessKey, Invite, Place, Relay};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # let key: AccessKey = format!("efema_{}", "ab".repeat(32)).parse()?;
/// // On the device that syncs already.
/// let invite = Invite::to_relay("notes".parse()?, "https://sync.example.com", key);
/// let line = invite.expose();
/// assert!(line.starts_with("EFEMA:1:"));
///
/// // On the new one.
/// let invite: Invite = line.parse()?;
/// println!("Join {} at {}?", invite.stream(), invite.place().url());
/// let Place::Relay { url, key, .. } = invite.place() else { return Ok(()) };
/// let relay = Relay::new(url, key.clone())?;
/// # let _ = relay;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct Invite {
    stream: StreamName,
    place: Place,
}

/// Where the stream of an [`Invite`] is, and what lets a device in.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Place {
    /// On a relay: what [`Relay::new`](crate::Relay::new) takes.
    #[non_exhaustive]
    Relay {
        /// The relay's address.
        url: String,
        /// The key to the space the stream is in.
        key: AccessKey,
    },
    /// In an S3 bucket: what [`Bucket::new`](crate::Bucket::new) and
    /// [`Bucket::within`](crate::Bucket::within) take.
    #[non_exhaustive]
    Bucket {
        /// The bucket's address.
        url: String,
        /// Its region.
        region: String,
        /// The prefix the stream is under, if not at the bucket's root.
        prefix: Option<String>,
        /// The access key's id.
        id: String,
        /// The access key's secret.
        secret: String,
    },
    /// On a WebDAV share: what [`WebDav::new`](crate::WebDav::new) takes.
    #[non_exhaustive]
    WebDav {
        /// The address of the share's folder.
        url: String,
        /// The user to log in as.
        user: String,
        /// The password to log in with.
        password: String,
    },
}

/// Why a text is not an invitation this library reads. None of these repeats
/// the text: it may be somebody's secret.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InviteError {
    /// Something else altogether - a link, a key, another app's code.
    #[error("this is not an efema invitation: one starts with `{SCHEME}`")]
    NotAnInvite,
    /// An invitation, but not all of it, or with a letter gone wrong.
    #[error("the invitation is cut short or mistyped: copy or scan it again")]
    Damaged,
    /// An invitation of a newer format, or into a kind of place this library
    /// does not know. The app has to be updated to read it.
    #[error("the invitation was made by a newer app: update this one to use it")]
    Newer,
    /// Whole, and not something this format describes.
    #[error("the invitation does not say where the stream is: ask for another")]
    Malformed,
}

/// An invitation as CBOR. A field added later takes an unused number, and
/// this version of the library passes over it.
#[derive(Encode, Decode)]
#[cbor(map)]
struct Message {
    /// The kind of place.
    #[n(0)]
    place: u8,
    #[n(1)]
    stream: String,
    #[n(2)]
    url: String,
    /// The access key's 32 bytes, for a relay.
    #[cbor(n(3), with = "minicbor::bytes")]
    key: Option<Vec<u8>>,
    /// The user of a share, or the id of a bucket's access key.
    #[n(4)]
    user: Option<String>,
    /// The password of a share, or the secret of a bucket's access key.
    #[n(5)]
    secret: Option<String>,
    #[n(6)]
    region: Option<String>,
    #[n(7)]
    prefix: Option<String>,
}

impl Invite {
    /// An invitation to `stream` on the relay at `url`, with an access key to
    /// its space - best a key of the new device's own, so that it can be
    /// revoked alone.
    pub fn to_relay(stream: StreamName, url: impl Into<String>, key: AccessKey) -> Self {
        Self { stream, place: Place::Relay { url: url.into(), key } }
    }

    /// An invitation to `stream` in the bucket at `url` in `region`, under
    /// `prefix` if it is not at the root, with an access key and its secret.
    ///
    /// Not for [temporary credentials](crate::CredentialsProvider): they
    /// would run out on the new device with nothing to ask for the next ones.
    pub fn to_bucket(
        stream: StreamName,
        url: impl Into<String>,
        region: impl Into<String>,
        prefix: Option<String>,
        id: impl Into<String>,
        secret: impl Into<String>,
    ) -> Self {
        let (url, region, id, secret) = (url.into(), region.into(), id.into(), secret.into());
        Self { stream, place: Place::Bucket { url, region, prefix, id, secret } }
    }

    /// An invitation to `stream` in the WebDAV folder at `url`, with the login
    /// to it.
    pub fn to_share(
        stream: StreamName,
        url: impl Into<String>,
        user: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self { stream, place: Place::WebDav { url: url.into(), user: user.into(), password: password.into() } }
    }

    /// The stream the invitation is to.
    pub fn stream(&self) -> &StreamName {
        &self.stream
    }

    /// Where the stream is, and what lets a device in.
    pub fn place(&self) -> &Place {
        &self.place
    }

    /// The invitation as text, secrets included: to show as a QR code or to
    /// copy. Capital letters, digits and `:` - what a QR code packs densest.
    pub fn expose(&self) -> String {
        let stream = self.stream.to_string();
        let blank = Message {
            place: 0,
            stream,
            url: String::new(),
            key: None,
            user: None,
            secret: None,
            region: None,
            prefix: None,
        };
        let message = match self.place.clone() {
            Place::Relay { url, key } => Message { place: RELAY, url, key: Some(key.expose_bytes().to_vec()), ..blank },
            Place::Bucket { url, region, prefix, id, secret } => Message {
                place: BUCKET,
                url,
                user: Some(id),
                secret: Some(secret),
                region: Some(region),
                prefix,
                ..blank
            },
            Place::WebDav { url, user, password } => {
                Message { place: WEBDAV, url, user: Some(user), secret: Some(password), ..blank }
            }
        };
        let mut bytes = wire::encode(&message);
        bytes.extend_from_slice(&check(&bytes));
        format!("{SCHEME}{VERSION}:{}", base32(&bytes))
    }
}

impl Place {
    /// The address the invitation leads to: what to show a person before
    /// their device goes there.
    pub fn url(&self) -> &str {
        match self {
            Self::Relay { url, .. } | Self::Bucket { url, .. } | Self::WebDav { url, .. } => url,
        }
    }
}

impl std::str::FromStr for Invite {
    type Err = InviteError;

    /// Reads an invitation in either case, with whatever spaces and line
    /// breaks it picked up on the way.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text: String = text.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_ascii_uppercase()).collect();
        let rest = text.strip_prefix(SCHEME).ok_or(InviteError::NotAnInvite)?;
        let (version, body) = rest.split_once(':').ok_or(InviteError::Damaged)?;
        if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
            return Err(InviteError::Damaged);
        }
        // A number too large to read is a newer version all the same; there
        // was none before the first.
        match version.parse::<u32>() {
            Ok(VERSION) => {}
            Ok(0) => return Err(InviteError::Damaged),
            _ => return Err(InviteError::Newer),
        }

        let bytes = unbase32(body).ok_or(InviteError::Damaged)?;
        let split = bytes.len().checked_sub(CHECK_LEN).ok_or(InviteError::Damaged)?;
        let (message, found) = bytes.split_at(split);
        if check(message) != found {
            return Err(InviteError::Damaged);
        }

        let message: Message = wire::decode(message).map_err(|_| InviteError::Malformed)?;
        let place = match message.place {
            RELAY => {
                let key = message.key.and_then(|key| key.try_into().ok()).ok_or(InviteError::Malformed)?;
                Place::Relay { url: message.url, key: AccessKey::from_bytes(key) }
            }
            BUCKET => Place::Bucket {
                url: message.url,
                region: message.region.ok_or(InviteError::Malformed)?,
                prefix: message.prefix,
                id: message.user.ok_or(InviteError::Malformed)?,
                secret: message.secret.ok_or(InviteError::Malformed)?,
            },
            WEBDAV => Place::WebDav {
                url: message.url,
                user: message.user.ok_or(InviteError::Malformed)?,
                password: message.secret.ok_or(InviteError::Malformed)?,
            },
            _ => return Err(InviteError::Newer),
        };
        Ok(Self { stream: message.stream.parse().map_err(|_| InviteError::Malformed)?, place })
    }
}

impl fmt::Debug for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Invite({} at {:?})", self.stream, self.place)
    }
}

impl fmt::Debug for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Relay { url, key } => write!(f, "Relay({url}, {key:?})"),
            Self::Bucket { url, region, prefix, id, .. } => {
                write!(f, "Bucket({url}, {region}, {}, {id})", prefix.as_deref().unwrap_or("no prefix"))
            }
            Self::WebDav { url, user, .. } => write!(f, "WebDav({url}, {user})"),
        }
    }
}

/// The first bytes of a hash over `message`: a line cut short or mistyped
/// does not end in them. It guards against accidents, not against a person.
fn check(message: &[u8]) -> [u8; CHECK_LEN] {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN);
    hasher.update(message);
    let hash: [u8; 32] = hasher.finalize().into();
    std::array::from_fn(|i| hash[i])
}

/// Base32 without padding (RFC 4648).
fn base32(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let (mut held, mut bits) = (0u32, 0);
    for byte in bytes {
        held = held << 8 | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            text.push(char::from(ALPHABET[(held >> bits & 31) as usize]));
        }
    }
    if bits > 0 {
        text.push(char::from(ALPHABET[(held << (5 - bits) & 31) as usize]));
    }
    text
}

/// What `text` spells in base32, or `None` for a letter outside the alphabet
/// or an end no bytes come to. One spelling per value: bits left over at the
/// end are zeros.
fn unbase32(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() * 5 / 8);
    let (mut held, mut bits) = (0u32, 0);
    for letter in text.bytes() {
        let value = ALPHABET.iter().position(|&l| l == letter)?;
        held = held << 5 | u32::try_from(value).ok()?;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits & 0xff) as u8);
        }
    }
    (bits < 5 && held & ((1 << bits) - 1) == 0).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> AccessKey {
        AccessKey::from_bytes([0x5a; 32])
    }

    fn stream() -> StreamName {
        "notes".parse().unwrap()
    }

    fn each() -> [Invite; 4] {
        let url = "https://notes.s3.example.com";
        [
            Invite::to_relay(stream(), "https://sync.example.com", key()),
            Invite::to_bucket(stream(), url, "eu-1", Some("apps/vault".into()), "AKIDEXAMPLE", "not a secret"),
            Invite::to_bucket(stream(), url, "eu-1", None, "AKIDEXAMPLE", "not a secret"),
            Invite::to_share(stream(), "https://cloud.example.com/dav/me", "me", "not a password"),
        ]
    }

    /// The text of any `message`, checked as a real one is.
    fn text_of(message: &[u8]) -> String {
        let mut bytes = message.to_vec();
        bytes.extend_from_slice(&check(message));
        format!("EFEMA:1:{}", base32(&bytes))
    }

    #[test]
    fn an_invitation_comes_back_as_it_was() {
        for invite in each() {
            let line = invite.expose();
            assert_eq!(line.parse::<Invite>().unwrap(), invite);
            // As a person or a messenger may hand it over.
            assert_eq!(line.to_lowercase().parse::<Invite>().unwrap(), invite);
            let (start, end) = line.split_at(line.len() / 2);
            assert_eq!(format!("  {start}\r\n{end} \n").parse::<Invite>().unwrap(), invite);
        }
    }

    #[test]
    fn a_qr_code_packs_every_letter_of_it() {
        for invite in each() {
            let line = invite.expose();
            assert!(
                line.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b':'),
                "outside QR's alphanumeric mode: {line}"
            );
        }
    }

    #[test]
    fn an_invitation_cut_anywhere_is_damaged_and_not_another() {
        for invite in each() {
            let line = invite.expose();
            for len in SCHEME.len()..line.len() {
                assert_eq!(line[..len].parse::<Invite>(), Err(InviteError::Damaged), "cut to {len}");
            }
        }
    }

    /// A letter too many carries no whole byte, so the bytes read and their
    /// check are right: only the count of letters tells.
    #[test]
    fn a_letter_too_many_is_damaged_whatever_the_length() {
        for name in ["n", "no", "not", "note", "notes"] {
            let line = Invite::to_relay(name.parse().unwrap(), "https://sync.example.com", key()).expose();
            assert_eq!(format!("{line}A").parse::<Invite>(), Err(InviteError::Damaged), "{line}");
        }
    }

    #[test]
    fn a_letter_gone_wrong_is_damaged_wherever_it_is() {
        let line = each()[0].expose();
        for at in "EFEMA:1:".len()..line.len() {
            let wrong = if line.as_bytes()[at] == b'A' { "B" } else { "A" };
            let mut text = line.clone();
            text.replace_range(at..=at, wrong);
            assert_eq!(text.parse::<Invite>(), Err(InviteError::Damaged), "letter {at}");
        }
        for text in ["EFEMA:1:", "EFEMA:1:A", "EFEMA:1:0189", "EFEMA::AAAA", "EFEMA:x:AAAA", "EFEMA:0:AAAA", "efema:"] {
            assert_eq!(text.parse::<Invite>(), Err(InviteError::Damaged), "{text}");
        }
    }

    #[test]
    fn what_is_something_else_is_said_to_be() {
        let access = key().expose();
        for text in ["", "https://sync.example.com", access.as_str(), "WIFI:S:home;;", "EFEMA1:AAAA"] {
            assert_eq!(text.parse::<Invite>(), Err(InviteError::NotAnInvite), "{text}");
        }
    }

    #[test]
    fn a_newer_invitation_asks_for_a_newer_app() {
        // Whatever comes after the number, in whatever alphabet.
        for text in ["EFEMA:2:ANYTHING-AT-ALL", "EFEMA:2:", "EFEMA:99999999999:X"] {
            assert_eq!(text.parse::<Invite>(), Err(InviteError::Newer), "{text}");
        }
        // A kind of place that came later, within this version.
        let mut e = minicbor::Encoder::new(Vec::new());
        e.map(3).unwrap().u8(0).unwrap().u8(4).unwrap();
        e.u8(1).unwrap().str("notes").unwrap().u8(2).unwrap().str("https://x.example.com").unwrap();
        assert_eq!(text_of(&e.into_writer()).parse::<Invite>(), Err(InviteError::Newer));
    }

    #[test]
    fn a_field_added_later_is_passed_over() {
        let mut e = minicbor::Encoder::new(Vec::new());
        e.map(5).unwrap().u8(0).unwrap().u8(RELAY).unwrap();
        e.u8(1).unwrap().str("notes").unwrap().u8(2).unwrap().str("https://sync.example.com").unwrap();
        e.u8(3).unwrap().bytes(&[0x5a; 32]).unwrap().u8(23).unwrap().str("something new").unwrap();
        assert_eq!(text_of(&e.into_writer()).parse::<Invite>().unwrap(), each()[0]);
    }

    #[test]
    fn a_whole_invitation_that_says_too_little_is_malformed() {
        let without = |field: u8| {
            // A bucket's fields, but for one.
            let texts = [(1, "notes"), (2, "https://b.example.com"), (4, "id"), (5, "secret"), (6, "region")];
            let mut e = minicbor::Encoder::new(Vec::new());
            e.map(5).unwrap().u8(0).unwrap().u8(BUCKET).unwrap();
            for (key, text) in texts.into_iter().filter(|(key, _)| *key != field) {
                e.u8(key).unwrap().str(text).unwrap();
            }
            text_of(&e.into_writer()).parse::<Invite>()
        };
        for field in [1, 2, 4, 5, 6] {
            assert_eq!(without(field), Err(InviteError::Malformed), "without {field}");
        }
        let relay = |stream: &str, key: &[u8]| {
            let mut e = minicbor::Encoder::new(Vec::new());
            e.map(4).unwrap().u8(0).unwrap().u8(RELAY).unwrap();
            e.u8(1).unwrap().str(stream).unwrap().u8(2).unwrap().str("https://sync.example.com").unwrap();
            e.u8(3).unwrap().bytes(key).unwrap();
            text_of(&e.into_writer()).parse::<Invite>()
        };
        assert!(relay("notes", &[1; 32]).is_ok());
        assert_eq!(relay("notes", &[1; 31]), Err(InviteError::Malformed));
        assert_eq!(relay("not a name", &[1; 32]), Err(InviteError::Malformed));
        assert_eq!(text_of(b"").parse::<Invite>(), Err(InviteError::Malformed));
    }

    #[test]
    fn neither_debug_nor_an_error_shows_a_secret() {
        for invite in each() {
            let shown = format!("{invite:?}");
            assert!(shown.contains("notes at ") && shown.contains("example.com"), "{shown}");
            for secret in ["not a secret", "not a password", "5a5a"] {
                assert!(!shown.contains(secret), "{shown}");
            }
        }
        // A secret pasted where an invitation goes.
        let pasted = key().expose();
        let error = pasted.parse::<Invite>().unwrap_err();
        assert!(!format!("{error} {error:?}").contains("5a5a"));
    }

    #[test]
    fn base32_is_the_one_everyone_writes() {
        // RFC 4648, section 10, without the padding.
        for (bytes, text) in
            [("", ""), ("f", "MY"), ("fo", "MZXQ"), ("foo", "MZXW6"), ("foob", "MZXW6YQ"), ("foobar", "MZXW6YTBOI")]
        {
            assert_eq!(base32(bytes.as_bytes()), text);
            assert_eq!(unbase32(text).unwrap(), bytes.as_bytes());
        }
        for text in ["M", "MZX", "MZXW6Y", "MZ", "M1", "M="] {
            assert_eq!(unbase32(text), None, "{text}");
        }
    }
}
