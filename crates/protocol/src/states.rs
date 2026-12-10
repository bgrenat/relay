//! Compact wire form of [`Message::PlayerStates`](crate::Message::PlayerStates).
//!
//! ```text
//! tick u32 | count u16 | origin 3×i32 (whole metres) | count × record
//! record: uid varint | flags u8 | offset 3×i16 | heading u8 | speed i16
//!         | vehicle varint (only if flag HAS_VEHICLE)
//! ```
//!
//! Integers are little-endian, varints are LEB128. Positions are offsets from
//! the batch origin in steps of 1/128 m, so one batch covers at most
//! [`MAX_BATCH_SPAN_M`] per axis; [`split_player_states`] cuts lists
//! accordingly. A record is 12 bytes for a player on foot with `uid < 16384`.
//!
//! This is lossy: position error is at most 1/256 m per axis, heading error at
//! most π/256 rad (returned in `[-π, π)`), speed error at most 1/256 m/s and
//! speed is clamped to ±256 m/s.

use std::f32::consts::TAU;

use crate::{HEADER_LEN, PlayerState, ProtocolError};

/// Largest distance per axis between two players of one batch, metres.
pub const MAX_BATCH_SPAN_M: f32 = 508.0;

/// Bytes of a player batch packet before the first record.
pub const PLAYER_BATCH_OVERHEAD: usize = HEADER_LEN + 4 + 2 + 3 * 4;

/// Position and speed steps per metre (and per m/s).
const STEPS_PER_UNIT: f32 = 128.0;
/// Heading steps per full turn.
const HEADING_STEPS: f32 = 256.0;
const SEATED: u8 = 1;
const HAS_VEHICLE: u8 = 2;
/// Record bytes besides the two varints: flags, offsets, heading, speed.
const FIXED_RECORD_LEN: usize = 1 + 6 + 1 + 2;

fn varint_len(v: u64) -> usize {
    (64 - v.leading_zeros()).div_ceil(7).max(1) as usize
}

/// Encoded size of one player record.
pub fn player_record_len(s: &PlayerState) -> usize {
    varint_len(u64::from(s.uid)) + FIXED_RECORD_LEN + s.vehicle_uid.map_or(0, varint_len)
}

/// Smallest and largest coordinate per axis.
#[derive(Clone, Copy)]
struct Bounds {
    min: [f32; 3],
    max: [f32; 3],
}

impl Bounds {
    fn at(p: [f32; 3]) -> Self {
        Self { min: p, max: p }
    }

    fn with(self, p: [f32; 3]) -> Self {
        Self {
            min: std::array::from_fn(|i| self.min[i].min(p[i])),
            max: std::array::from_fn(|i| self.max[i].max(p[i])),
        }
    }

    fn fits(&self) -> bool {
        (0..3).all(|i| self.max[i] - self.min[i] <= MAX_BATCH_SPAN_M)
    }

    fn origin(&self) -> [i32; 3] {
        std::array::from_fn(|i| ((self.min[i] + self.max[i]) / 2.0).floor() as i32)
    }
}

fn bounds(states: &[PlayerState]) -> Option<Bounds> {
    let first = Bounds::at(states.first()?.pos);
    Some(states.iter().fold(first, |b, s| b.with(s.pos)))
}

/// Cuts `states` into consecutive batches that each encode to at most
/// `max_packet_len` bytes and span at most [`MAX_BATCH_SPAN_M`]. A batch holds
/// at least one state, even if `max_packet_len` is too small for it.
pub fn split_player_states(states: &[PlayerState], max_packet_len: usize) -> Vec<&[PlayerState]> {
    let mut batches = Vec::new();
    let mut rest = states;
    while let Some(first) = rest.first() {
        let mut area = Bounds::at(first.pos);
        let mut len = PLAYER_BATCH_OVERHEAD + player_record_len(first);
        let mut count = 1;
        for s in &rest[1..] {
            area = area.with(s.pos);
            len += player_record_len(s);
            if len > max_packet_len || !area.fits() || count == usize::from(u16::MAX) {
                break;
            }
            count += 1;
        }
        let (batch, tail) = rest.split_at(count);
        batches.push(batch);
        rest = tail;
    }
    batches
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Serialises a batch. Fails if it spans more than [`MAX_BATCH_SPAN_M`] or
/// holds more than `u16::MAX` states.
pub(crate) fn encode_batch(tick: u32, states: &[PlayerState]) -> Result<Vec<u8>, ProtocolError> {
    let count = u16::try_from(states.len())
        .map_err(|_| ProtocolError::BadStateBatch("too many states"))?;
    let area = bounds(states);
    if area.is_some_and(|b| !b.fits()) {
        return Err(ProtocolError::BadStateBatch("players too far apart for one batch"));
    }
    let origin = area.map_or([0; 3], |b| b.origin());

    let mut out = Vec::with_capacity(18 + states.len() * 12);
    out.extend_from_slice(&tick.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    for axis in origin {
        out.extend_from_slice(&axis.to_le_bytes());
    }
    for s in states {
        put_varint(&mut out, u64::from(s.uid));
        let seated = if s.is_seated { SEATED } else { 0 };
        let vehicle = if s.vehicle_uid.is_some() { HAS_VEHICLE } else { 0 };
        out.push(seated | vehicle);
        for (pos, base) in s.pos.iter().zip(origin) {
            // `as` saturates, and maps NaN to 0.
            let offset = ((pos - base as f32) * STEPS_PER_UNIT).round() as i16;
            out.extend_from_slice(&offset.to_le_bytes());
        }
        let turn = (s.heading.rem_euclid(TAU) / TAU * HEADING_STEPS).round();
        out.push(turn as u32 as u8);
        out.extend_from_slice(&((s.speed * STEPS_PER_UNIT).round() as i16).to_le_bytes());
        if let Some(v) = s.vehicle_uid {
            put_varint(&mut out, v);
        }
    }
    Ok(out)
}

/// Cursor over an untrusted payload.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], ProtocolError> {
        let (head, tail) = self
            .0
            .split_first_chunk::<N>()
            .ok_or(ProtocolError::BadStateBatch("truncated"))?;
        self.0 = tail;
        Ok(*head)
    }

    fn varint(&mut self) -> Result<u64, ProtocolError> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let [byte] = self.take()?;
            let bits = u64::from(byte & 0x7F);
            if shift == 63 && bits > 1 {
                break;
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(ProtocolError::BadStateBatch("number too large"))
    }

    fn record(&mut self, origin: [i32; 3]) -> Result<PlayerState, ProtocolError> {
        let uid = u32::try_from(self.varint()?)
            .map_err(|_| ProtocolError::BadStateBatch("player id too large"))?;
        let [flags] = self.take()?;
        if flags & !(SEATED | HAS_VEHICLE) != 0 {
            return Err(ProtocolError::BadStateBatch("unknown flags"));
        }
        let mut pos = [0.0; 3];
        for (axis, base) in pos.iter_mut().zip(origin) {
            let offset = i16::from_le_bytes(self.take()?);
            *axis = base as f32 + f32::from(offset) / STEPS_PER_UNIT;
        }
        let [turn] = self.take()?;
        let speed = f32::from(i16::from_le_bytes(self.take()?)) / STEPS_PER_UNIT;
        let vehicle_uid = if flags & HAS_VEHICLE != 0 { Some(self.varint()?) } else { None };
        Ok(PlayerState {
            uid,
            pos,
            heading: f32::from(turn as i8) * (TAU / HEADING_STEPS),
            speed,
            is_seated: flags & SEATED != 0,
            vehicle_uid,
        })
    }
}

/// Parses a batch payload. Never panics.
pub(crate) fn decode_batch(payload: &[u8]) -> Result<(u32, Vec<PlayerState>), ProtocolError> {
    let mut r = Reader(payload);
    let tick = u32::from_le_bytes(r.take()?);
    let count = u16::from_le_bytes(r.take()?);
    let mut origin = [0; 3];
    for axis in &mut origin {
        *axis = i32::from_le_bytes(r.take()?);
    }
    let states = (0..count).map(|_| r.record(origin)).collect::<Result<Vec<_>, _>>()?;
    if !r.0.is_empty() {
        return Err(ProtocolError::BadStateBatch("trailing bytes"));
    }
    Ok((tick, states))
}

#[cfg(test)]
mod tests;
