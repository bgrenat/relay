//! `relay-protocol` — wire format shared by server and clients.
//!
//! A packet is a fixed 14-byte [`PacketHeader`] followed by a payload: bincode,
//! except [`Message::PlayerStates`], which uses a compact lossy form.
//! [`encode`] and [`decode`] are the only entry points most callers need:
//! `decode(&encode(&m, f)?)? == (m, f)` for every other message.
//!
//! Reliability (sequence numbers, ACKs, sessions) is the transport's job, not
//! this crate's; it only carries the opaque `flags` byte for it.

mod error;
mod header;
mod message;
mod states;

pub use error::ProtocolError;
pub use header::{HEADER_LEN, MAX_PAYLOAD_LEN, PacketHeader, packet_crc32};
pub use message::{
    EventArg, Message, MessageType, NetEvent, PlayerState, RejectReason, VehicleState,
};
pub use states::{
    MAX_BATCH_SPAN_M, PLAYER_BATCH_OVERHEAD, player_record_len, split_player_states,
};

use bincode::Options;
use serde::{Serialize, de::DeserializeOwned};

/// Packet magic, ASCII `"RLY1"` read as a big-endian `u32`.
pub const MAGIC: u32 = u32::from_be_bytes(*b"RLY1");

/// Wire protocol version. Bump on any incompatible change to the header or payloads.
pub const PROTOCOL_VERSION: u8 = 3;

/// Encoded size of one [`VehicleState`].
pub const VEHICLE_STATE_LEN: usize = 32;

/// Fixed overhead of a [`Message::VehicleStates`] packet: header + `u32` tick + `u64` vec length.
pub const STATE_BATCH_OVERHEAD: usize = HEADER_LEN + 4 + 8;

fn codec() -> impl Options {
    bincode::DefaultOptions::new()
        .with_limit(MAX_PAYLOAD_LEN as u64)
        .with_little_endian()
        .with_fixint_encoding()
        .reject_trailing_bytes()
}

fn to_payload<T: Serialize>(body: &T) -> Result<Vec<u8>, ProtocolError> {
    Ok(codec().serialize(body)?)
}

fn from_payload<T: DeserializeOwned>(payload: &[u8]) -> Result<T, ProtocolError> {
    Ok(codec().deserialize(payload)?)
}

/// Encodes `msg` into a complete packet (header + payload) with a valid CRC.
///
/// `flags` is copied into the header untouched. Fails only if the payload
/// exceeds [`MAX_PAYLOAD_LEN`].
pub fn encode(msg: &Message, flags: u8) -> Result<Vec<u8>, ProtocolError> {
    let payload = match msg {
        Message::PlayerState(s) => to_payload(s)?,
        Message::VehicleState(s) => to_payload(s)?,
        Message::NetEvent(e) => to_payload(e)?,
        Message::PositionRejected { reason, corrected } => to_payload(&(reason, corrected))?,
        Message::PlayerStates { tick, states } => states::encode_batch(*tick, states)?,
        Message::VehicleStates { tick, states } => to_payload(&(tick, states))?,
    };
    let payload_len =
        u16::try_from(payload.len()).map_err(|_| ProtocolError::PayloadTooLarge(payload.len()))?;

    let mut packet = vec![0u8; HEADER_LEN + payload.len()];
    let mut header = PacketHeader {
        msg_type: msg.message_type(),
        flags,
        payload_len,
        crc32: 0,
    };
    header.write_to(&mut packet);
    packet[HEADER_LEN..].copy_from_slice(&payload);
    header.crc32 = packet_crc32(&packet);
    header.write_to(&mut packet);
    Ok(packet)
}

/// Decodes one complete packet, returning the message and the header flags.
///
/// Validation order: header fields, exact length, CRC32, then payload.
/// `bytes` must hold exactly one packet (one UDP datagram). Never panics.
pub fn decode(bytes: &[u8]) -> Result<(Message, u8), ProtocolError> {
    let header = PacketHeader::parse(bytes)?;
    let expected = HEADER_LEN + header.payload_len as usize;
    if bytes.len() < expected {
        return Err(ProtocolError::Truncated {
            expected,
            actual: bytes.len(),
        });
    }
    if bytes.len() > expected {
        return Err(ProtocolError::TrailingBytes {
            expected,
            actual: bytes.len(),
        });
    }
    let actual = packet_crc32(bytes);
    if actual != header.crc32 {
        return Err(ProtocolError::CrcMismatch {
            expected: header.crc32,
            actual,
        });
    }

    let payload = &bytes[HEADER_LEN..];
    let msg = match header.msg_type {
        MessageType::PlayerState => Message::PlayerState(from_payload(payload)?),
        MessageType::VehicleState => Message::VehicleState(from_payload(payload)?),
        MessageType::NetEvent => Message::NetEvent(from_payload(payload)?),
        MessageType::PositionRejected => {
            let (reason, corrected) = from_payload(payload)?;
            Message::PositionRejected { reason, corrected }
        }
        MessageType::PlayerStates => {
            let (tick, states) = states::decode_batch(payload)?;
            Message::PlayerStates { tick, states }
        }
        MessageType::VehicleStates => {
            let (tick, states) = from_payload(payload)?;
            Message::VehicleStates { tick, states }
        }
    };
    Ok((msg, header.flags))
}

#[cfg(test)]
mod tests;
