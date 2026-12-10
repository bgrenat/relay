//! Message bodies carried in packet payloads.

use serde::{Deserialize, Serialize};

use crate::ProtocolError;

/// Wire tag of a message, stored in the header `msg_type` byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MessageType {
    /// [`PlayerState`] snapshot.
    PlayerState = 1,
    /// [`VehicleState`] snapshot.
    VehicleState = 2,
    /// [`NetEvent`] script event.
    NetEvent = 3,
    /// Server refused a client state update.
    PositionRejected = 6,
    /// Several [`PlayerState`]s in one packet (server broadcast).
    PlayerStates = 7,
    /// Several [`VehicleState`]s in one packet (server broadcast).
    VehicleStates = 8,
}

impl MessageType {
    /// Wire byte for this type.
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Inverse of [`MessageType::as_u8`]; unknown bytes are an error.
    pub fn from_u8(v: u8) -> Result<Self, ProtocolError> {
        Ok(match v {
            1 => Self::PlayerState,
            2 => Self::VehicleState,
            3 => Self::NetEvent,
            6 => Self::PositionRejected,
            7 => Self::PlayerStates,
            8 => Self::VehicleStates,
            _ => return Err(ProtocolError::UnknownMessageType(v)),
        })
    }
}

/// Player state sent by clients and broadcast by the server.
///
/// Floats are carried as-is; the server's tick loop rejects non-finite or
/// implausible values (see [`PlayerState::is_finite`]).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlayerState {
    /// Player id assigned by the server.
    pub uid: u32,
    /// Position in metres (x, y, z).
    pub pos: [f32; 3],
    /// Heading in radians, +Y = north.
    pub heading: f32,
    /// Speed in m/s.
    pub speed: f32,
    /// Whether the player is inside a vehicle.
    pub is_seated: bool,
    /// Vehicle the player is in, if any.
    pub vehicle_uid: Option<u64>,
}

impl PlayerState {
    /// True when every float field is finite (no NaN / infinity).
    pub fn is_finite(&self) -> bool {
        self.pos.iter().all(|v| v.is_finite()) && self.heading.is_finite() && self.speed.is_finite()
    }
}

/// Vehicle state.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VehicleState {
    /// Persistent vehicle id.
    pub uid: u64,
    /// Position in metres.
    pub pos: [f32; 3],
    /// Heading in radians.
    pub heading: f32,
    /// Speed in m/s.
    pub speed: f32,
    /// Opaque model identifier.
    pub model_id: u32,
}

/// Script event argument. Mirrors the Lua values scripts may exchange.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EventArg {
    /// Lua `nil`.
    Nil,
    /// Lua boolean.
    Bool(bool),
    /// Lua integer.
    Int(i64),
    /// Lua float.
    Float(f64),
    /// Lua string (UTF-8).
    Str(String),
    /// Lua sequence table.
    List(Vec<EventArg>),
}

/// Script event, e.g. `relay:chat:message`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetEvent {
    /// `-1` = emitted by the server, `>= 0` = player uid that sent it.
    pub source: i32,
    /// Event name.
    pub name: String,
    /// Positional arguments.
    pub args: Vec<EventArg>,
}

/// Why the server refused a state update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    /// NaN or infinite field.
    NonFinite,
    /// Speed above the configured maximum.
    TooFast,
    /// Heading changed faster than allowed.
    ImpossibleTurn,
    /// Position outside the world bounds.
    OutOfBounds,
}

/// Any message the protocol can carry.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// See [`PlayerState`].
    PlayerState(PlayerState),
    /// See [`VehicleState`].
    VehicleState(VehicleState),
    /// See [`NetEvent`].
    NetEvent(NetEvent),
    /// State update refused; the client should snap back to `corrected`.
    PositionRejected {
        /// Reason for the refusal.
        reason: RejectReason,
        /// Last state the server accepted.
        corrected: PlayerState,
    },
    /// Batch of other players' states, sent once per tick per recipient.
    PlayerStates {
        /// Server tick the states belong to (for client-side interpolation).
        tick: u32,
        /// The states.
        states: Vec<PlayerState>,
    },
    /// Batch of vehicle states, same rules as [`Message::PlayerStates`].
    VehicleStates {
        /// Server tick the states belong to.
        tick: u32,
        /// The states.
        states: Vec<VehicleState>,
    },
}

impl Message {
    /// Wire tag of this message.
    pub fn message_type(&self) -> MessageType {
        match self {
            Self::PlayerState(_) => MessageType::PlayerState,
            Self::VehicleState(_) => MessageType::VehicleState,
            Self::NetEvent(_) => MessageType::NetEvent,
            Self::PositionRejected { .. } => MessageType::PositionRejected,
            Self::PlayerStates { .. } => MessageType::PlayerStates,
            Self::VehicleStates { .. } => MessageType::VehicleStates,
        }
    }
}
