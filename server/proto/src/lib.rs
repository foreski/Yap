//! Yap wire protocol (gateway frames). Shared by server and client.

pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/yap.v1.rs"));
}

#[cfg(feature = "login-key")]
pub mod login_key;

pub use prost::Message as ProstMessage;
use v1::{Frame, frame::Op};

pub const PROTOCOL_VERSION: u32 = 1;
/// Largest encoded frame either side will accept.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;
/// Largest message body, in Unicode scalar values.
pub const MAX_MESSAGE_CHARS: usize = 4000;
/// Prefix of an end-to-end encrypted message body (docs/E2EE.md).
pub const SEALED_PREFIX: &str = "yap1:";
/// Largest sealed message body, in bytes. Covers 4000 characters of plaintext plus per-member
/// key wraps, base64 expansion and header. Frames are capped at 64 KiB, so this fits.
pub const MAX_SEALED_CHARS: usize = 16 * 1024;

/// Smallest possible envelope: header, one key wrap, salt, body nonce, tag and at least one byte
/// of ciphertext, base64url-encoded. No real envelope is shorter, so plain text wearing the
/// prefix is not mistaken for one.
const MIN_SEALED_LEN: usize = 200;

/// True when `content` looks like an encrypted envelope rather than plaintext. The server cannot
/// check the ciphertext, only that this is a base64url body long enough to hold one.
pub fn is_sealed(content: &str) -> bool {
    let Some(body) = content.strip_prefix(SEALED_PREFIX) else { return false };
    body.len() >= MIN_SEALED_LEN && body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Largest accepted body: sealed envelopes get their own cap, because base64 plus one wrapped
/// key per member is far longer than the plaintext they carry.
pub fn max_content_chars(content: &str) -> usize {
    if is_sealed(content) { MAX_SEALED_CHARS } else { MAX_MESSAGE_CHARS }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecodeError {
    TooLarge(usize),
    Malformed,
    Empty,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::TooLarge(n) => write!(f, "frame too large ({n} bytes)"),
            DecodeError::Malformed => f.write_str("malformed frame"),
            DecodeError::Empty => f.write_str("frame has no op"),
        }
    }
}

impl std::error::Error for DecodeError {}

pub fn encode(seq: u64, op: Op) -> Vec<u8> {
    Frame { seq, op: Some(op) }.encode_to_vec()
}

/// Decode one frame, enforcing the size cap before parsing.
pub fn decode(bytes: &[u8]) -> Result<(u64, Op), DecodeError> {
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(DecodeError::TooLarge(bytes.len()));
    }
    let f = Frame::decode(bytes).map_err(|_| DecodeError::Malformed)?;
    f.op.map(|op| (f.seq, op)).ok_or(DecodeError::Empty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use v1::*;

    #[test]
    fn roundtrip_send_message() {
        let op = Op::SendMessage(SendMessage {
            channel_id: u64::MAX,
            nonce: "n1".into(),
            content: "hello ünïcode 🦜".into(),
            ..Default::default()
        });
        let bytes = encode(0, op.clone());
        assert_eq!(decode(&bytes).unwrap(), (0, op));
    }

    #[test]
    fn roundtrip_ready() {
        let op = Op::Ready(Ready {
            user: Some(User { id: 7, username: "pat".into(), ..Default::default() }),
            spaces: vec![Space {
                id: 1,
                name: "hq".into(),
                owner_id: 7,
                encrypted: true,
                channels: vec![Channel { id: 2, space_id: 1, name: "general".into(), position: 0, ..Default::default() }],
                ..Default::default()
            }],
            heartbeat_ms: 30_000,
            voice: vec![],
        });
        assert_eq!(decode(&encode(42, op.clone())).unwrap(), (42, op));
    }

    #[test]
    fn rejects_oversize_before_parsing() {
        let big = vec![0u8; MAX_FRAME_BYTES + 1];
        assert_eq!(decode(&big), Err(DecodeError::TooLarge(MAX_FRAME_BYTES + 1)));
    }

    #[test]
    fn rejects_garbage_and_empty() {
        assert_eq!(decode(&[0xff, 0xff, 0xff]), Err(DecodeError::Malformed));
        assert_eq!(decode(&Frame { seq: 1, op: None }.encode_to_vec()), Err(DecodeError::Empty));
    }

    #[test]
    fn unknown_fields_are_ignored() {
        // Field 99 (varint) appended: newer peers may add fields.
        let mut bytes = encode(3, Op::Ping(Ping { client_time_ms: 5 }));
        bytes.extend_from_slice(&[0x98, 0x06, 0x01]);
        assert_eq!(decode(&bytes).unwrap(), (3, Op::Ping(Ping { client_time_ms: 5 })));
    }
}
