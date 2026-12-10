use proptest::prelude::*;

use super::*;
use crate::{Message, decode, encode};

fn on_foot(uid: u32, pos: [f32; 3]) -> PlayerState {
    PlayerState { uid, pos, heading: 0.0, speed: 5.0, is_seated: false, vehicle_uid: None }
}

fn roundtrip(states: Vec<PlayerState>) -> Vec<PlayerState> {
    let bytes = encode(&Message::PlayerStates { tick: 9, states }, 0).unwrap();
    match decode(&bytes).unwrap() {
        (Message::PlayerStates { tick: 9, states }, _) => states,
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn player_on_foot_takes_twelve_bytes() {
    let s = on_foot(16_383, [10.0, -20.0, 16.0]);
    assert_eq!(player_record_len(&s), 12);
    let bytes = encode(&Message::PlayerStates { tick: 1, states: vec![s; 3] }, 0).unwrap();
    assert_eq!(bytes.len(), PLAYER_BATCH_OVERHEAD + 3 * 12);
}

#[test]
fn record_length_is_exact_for_extreme_ids() {
    for uid in [0, 127, 128, 16_384, u32::MAX] {
        for vehicle_uid in [None, Some(0), Some(300), Some(u64::MAX)] {
            let s = PlayerState { vehicle_uid, is_seated: true, ..on_foot(uid, [0.0; 3]) };
            let bytes = encode(&Message::PlayerStates { tick: 0, states: vec![s] }, 0).unwrap();
            assert_eq!(bytes.len(), PLAYER_BATCH_OVERHEAD + player_record_len(&s));
            assert_eq!(roundtrip(vec![s]), vec![s]);
        }
    }
}

#[test]
fn split_respects_packet_size() {
    let states: Vec<_> = (0..250).map(|i| on_foot(i, [i as f32, 0.0, 16.0])).collect();
    let batches = split_player_states(&states, 600);
    assert!(batches.len() > 1);
    for batch in &batches {
        let msg = Message::PlayerStates { tick: 0, states: batch.to_vec() };
        assert!(encode(&msg, 0).unwrap().len() <= 600);
    }
    assert_eq!(batches.concat(), states);
}

#[test]
fn split_separates_players_too_far_apart() {
    let states = [on_foot(1, [0.0; 3]), on_foot(2, [5000.0, 0.0, 0.0])];
    assert_eq!(split_player_states(&states, 1200).len(), 2);
    let msg = Message::PlayerStates { tick: 0, states: states.to_vec() };
    assert!(encode(&msg, 0).is_err());
}

#[test]
fn split_never_yields_an_empty_batch() {
    let states = [on_foot(1, [0.0; 3]); 2];
    assert_eq!(split_player_states(&states, 0).len(), 2);
    assert!(split_player_states(&[], 1200).is_empty());
}

#[test]
fn malformed_payloads_are_refused() {
    let good = encode_batch(1, &[on_foot(1, [0.0; 3])]).unwrap();
    assert!(decode_batch(&good).is_ok());
    assert!(decode_batch(&good[..good.len() - 1]).is_err());
    assert!(decode_batch(&[good.clone(), vec![0]].concat()).is_err());
    let mut unknown_flag = good;
    unknown_flag[19] = 0x80;
    assert!(decode_batch(&unknown_flag).is_err());
}

proptest! {
    #[test]
    fn prop_position_error_is_below_one_centimetre(
        centre in [-10_000.0f32..10_000.0, -10_000.0f32..10_000.0, -500.0f32..500.0],
        offsets in prop::collection::vec([-250.0f32..250.0, -250.0f32..250.0, -250.0f32..250.0], 1..20),
        heading in -10.0f32..10.0,
        speed in -200.0f32..200.0,
    ) {
        let states: Vec<_> = offsets
            .iter()
            .enumerate()
            .map(|(i, o)| PlayerState {
                heading,
                speed,
                ..on_foot(i as u32, std::array::from_fn(|a| centre[a] + o[a]))
            })
            .collect();
        for (sent, got) in states.iter().zip(roundtrip(states.clone())) {
            let error: f32 = (0..3).map(|a| (sent.pos[a] - got.pos[a]).powi(2)).sum::<f32>().sqrt();
            prop_assert!(error < 0.01, "{error} m for {:?}", sent.pos);
            let turn = (got.heading - heading + TAU / 2.0).rem_euclid(TAU) - TAU / 2.0;
            prop_assert!(turn.abs() <= TAU / HEADING_STEPS / 2.0 + 1e-4);
            prop_assert!((got.speed - speed).abs() <= 0.005);
        }
    }

    #[test]
    fn prop_decode_batch_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..128)) {
        let _ = decode_batch(&bytes);
    }
}
