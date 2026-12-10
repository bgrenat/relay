use super::*;
use proptest::prelude::*;

fn sample_state() -> PlayerState {
    PlayerState {
        uid: 42,
        pos: [10.5, -20.25, 5.75],
        heading: std::f32::consts::FRAC_PI_4,
        speed: 12.5,
        is_seated: true,
        vehicle_uid: Some(7),
    }
}

fn exact_state() -> PlayerState {
    PlayerState { heading: 0.0, ..sample_state() }
}

fn all_samples() -> Vec<Message> {
    vec![
        Message::PlayerState(sample_state()),
        Message::VehicleState(VehicleState {
            uid: u64::MAX,
            pos: [1.0, 2.0, 3.0],
            heading: 0.5,
            speed: 30.0,
            model_id: 9,
        }),
        Message::NetEvent(NetEvent {
            source: -1,
            name: "relay:chat:message".into(),
            args: vec![
                EventArg::Str("Bonjour".into()),
                EventArg::Int(1000),
                EventArg::List(vec![EventArg::Nil, EventArg::Bool(true), EventArg::Float(1.5)]),
            ],
        }),
        Message::PositionRejected {
            reason: RejectReason::TooFast,
            corrected: sample_state(),
        },
        Message::PlayerStates {
            tick: 7,
            // Batches are lossy: these values are exactly representable.
            states: vec![exact_state(), PlayerState { vehicle_uid: None, ..exact_state() }],
        },
        Message::PlayerStates { tick: 0, states: vec![] },
        Message::VehicleStates { tick: u32::MAX, states: vec![sample_vehicle(); 2] },
    ]
}

#[test]
fn batch_size_constants_are_exact() {
    let batch = encode(&Message::VehicleStates { tick: 1, states: vec![sample_vehicle(); 3] }, 0).unwrap();
    assert_eq!(batch.len(), STATE_BATCH_OVERHEAD + 3 * VEHICLE_STATE_LEN);
}

fn sample_vehicle() -> VehicleState {
    VehicleState { uid: 7, pos: [1.0, 2.0, 3.0], heading: 0.5, speed: 30.0, model_id: 9 }
}

#[test]
fn previous_protocol_version_is_refused() {
    let mut bytes = encode(&Message::PlayerState(sample_state()), 0).unwrap();
    bytes[4] = 2;
    assert!(matches!(decode(&bytes), Err(ProtocolError::UnsupportedVersion(2))));
}

#[test]
fn magic_spells_rly1() {
    assert_eq!(MAGIC.to_be_bytes(), *b"RLY1");
}

#[test]
fn message_type_byte_roundtrip() {
    for v in 0..=u8::MAX {
        match MessageType::from_u8(v) {
            Ok(t) => assert_eq!(t.as_u8(), v),
            Err(ProtocolError::UnknownMessageType(b)) => assert_eq!(b, v),
            Err(e) => panic!("unexpected error {e}"),
        }
    }
}

#[test]
fn every_message_roundtrips_with_flags() {
    for msg in all_samples() {
        let bytes = encode(&msg, 0xA5).unwrap();
        assert_eq!(decode(&bytes).unwrap(), (msg, 0xA5));
    }
}

#[test]
fn header_carries_payload_len_and_type() {
    let bytes = encode(&Message::PlayerState(sample_state()), 0).unwrap();
    let h = PacketHeader::parse(&bytes).unwrap();
    assert_eq!(h.msg_type, MessageType::PlayerState);
    assert_eq!(HEADER_LEN + h.payload_len as usize, bytes.len());
}

#[test]
fn crc_detects_every_single_bit_flip() {
    for msg in all_samples() {
        let good = encode(&msg, 0).unwrap();
        for bit in 0..good.len() * 8 {
            let mut bad = good.clone();
            bad[bit / 8] ^= 1 << (bit % 8);
            assert!(decode(&bad).is_err(), "bit {bit} flip accepted for {msg:?}");
        }
    }
}

#[test]
fn payload_bit_flip_reports_crc_mismatch() {
    let mut bytes = encode(&Message::PlayerState(sample_state()), 0).unwrap();
    bytes[HEADER_LEN + 3] ^= 0x10;
    assert!(matches!(decode(&bytes), Err(ProtocolError::CrcMismatch { .. })));
}

#[test]
fn rejects_bad_magic_version_reserved() {
    let good = encode(&Message::PlayerState(sample_state()), 0).unwrap();

    let mut b = good.clone();
    b[0] = b'X';
    assert!(matches!(decode(&b), Err(ProtocolError::BadMagic(_))));

    let mut b = good.clone();
    b[4] = PROTOCOL_VERSION + 1;
    assert!(matches!(decode(&b), Err(ProtocolError::UnsupportedVersion(_))));

    let mut b = good;
    b[7] = 1;
    assert!(matches!(decode(&b), Err(ProtocolError::ReservedNotZero(1))));
}

#[test]
fn rejects_truncated_and_trailing() {
    let good = encode(&Message::PlayerState(sample_state()), 0).unwrap();

    assert!(matches!(decode(&good[..5]), Err(ProtocolError::Truncated { .. })));
    assert!(matches!(
        decode(&good[..good.len() - 1]),
        Err(ProtocolError::Truncated { .. })
    ));

    let mut long = good;
    long.push(0);
    assert!(matches!(decode(&long), Err(ProtocolError::TrailingBytes { .. })));
}

#[test]
fn rejects_payload_that_does_not_match_type() {
    // Valid header + CRC, but a PlayerState payload labelled as VehicleState.
    let mut bytes = encode(&Message::PlayerState(sample_state()), 0).unwrap();
    bytes[5] = MessageType::VehicleState.as_u8();
    let crc = packet_crc32(&bytes);
    bytes[10..14].copy_from_slice(&crc.to_le_bytes());
    assert!(matches!(decode(&bytes), Err(ProtocolError::Codec(_))));
}

#[test]
fn oversized_payload_is_refused() {
    let msg = Message::NetEvent(NetEvent {
        source: 0,
        name: "x".repeat(MAX_PAYLOAD_LEN + 1),
        args: vec![],
    });
    assert!(encode(&msg, 0).is_err());
}

#[test]
fn non_finite_state_is_flagged() {
    let mut s = sample_state();
    assert!(s.is_finite());
    s.speed = f32::NAN;
    assert!(!s.is_finite());
}

// ---------- property tests ----------

fn finite() -> impl Strategy<Value = f32> {
    -1.0e6f32..1.0e6f32
}

fn player_state() -> impl Strategy<Value = PlayerState> {
    (
        any::<u32>(),
        [finite(), finite(), finite()],
        finite(),
        finite(),
        any::<bool>(),
        any::<Option<u64>>(),
    )
        .prop_map(|(uid, pos, heading, speed, is_seated, vehicle_uid)| PlayerState {
            uid,
            pos,
            heading,
            speed,
            is_seated,
            vehicle_uid,
        })
}

fn event_arg() -> impl Strategy<Value = EventArg> {
    let leaf = prop_oneof![
        Just(EventArg::Nil),
        any::<bool>().prop_map(EventArg::Bool),
        any::<i64>().prop_map(EventArg::Int),
        (-1.0e9f64..1.0e9).prop_map(EventArg::Float),
        ".{0,32}".prop_map(EventArg::Str),
    ];
    leaf.prop_recursive(3, 32, 8, |inner| {
        prop::collection::vec(inner, 0..8).prop_map(EventArg::List)
    })
}

proptest! {
    #[test]
    fn prop_player_state_roundtrip(s in player_state(), flags in any::<u8>()) {
        let msg = Message::PlayerState(s);
        prop_assert_eq!(decode(&encode(&msg, flags).unwrap()).unwrap(), (msg, flags));
    }

    #[test]
    fn prop_vehicle_state_roundtrip(
        uid in any::<u64>(), pos in [finite(), finite(), finite()],
        heading in finite(), speed in finite(), model_id in any::<u32>(),
    ) {
        let msg = Message::VehicleState(VehicleState { uid, pos, heading, speed, model_id });
        prop_assert_eq!(decode(&encode(&msg, 0).unwrap()).unwrap(), (msg, 0));
    }

    #[test]
    fn prop_net_event_roundtrip(
        source in any::<i32>(), name in "[a-z:_]{1,48}",
        args in prop::collection::vec(event_arg(), 0..8),
    ) {
        let msg = Message::NetEvent(NetEvent { source, name, args });
        prop_assert_eq!(decode(&encode(&msg, 0).unwrap()).unwrap(), (msg, 0));
    }

    #[test]
    fn prop_decode_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..256)) {
        let _ = decode(&bytes);
    }

    #[test]
    fn prop_decode_garbage_after_valid_header_never_panics(
        ty in prop::sample::select(vec![1u8, 2, 3, 6, 7, 8]), payload in prop::collection::vec(any::<u8>(), 0..128),
    ) {
        let mut bytes = vec![0u8; HEADER_LEN + payload.len()];
        PacketHeader {
            msg_type: MessageType::from_u8(ty).unwrap(),
            flags: 0,
            payload_len: payload.len() as u16,
            crc32: 0,
        }.write_to(&mut bytes);
        bytes[HEADER_LEN..].copy_from_slice(&payload);
        let crc = packet_crc32(&bytes);
        bytes[10..14].copy_from_slice(&crc.to_le_bytes());
        let _ = decode(&bytes);
    }
}
