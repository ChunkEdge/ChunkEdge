//! Packet bodies in vanilla stream codec order, without framing or packet IDs.
use chunkedge_binary::{Decode, Encode, VarInt};

use super::{configuration, play};
use crate::entity_movement::{DeltaStep, PositionDelta, PositionPath};

fn check<'a, T: Decode<'a> + Encode>(bytes: &'a [u8]) -> T {
    let mut input = bytes;
    let packet = T::decode(&mut input).unwrap();
    assert!(input.is_empty());
    let mut output = vec![];
    packet.encode(&mut output).unwrap();
    assert_eq!(output, bytes);
    packet
}

#[test]
fn commands_use_numeric_suggestions_and_parser_options() {
    use play::commands_s2c::{NodeData, Parser, Suggestion};

    // One centered vec3 argument with two literal suggestions.
    let bytes = &[1, 0x12, 0, 1, b'p', 61, 1, 4, 2, 1, b'a', 1, b'b', 0];
    let commands = check::<configuration::CommandsS2c>(bytes);
    assert_eq!(
        commands.commands[0].data,
        NodeData::Argument {
            name: "p".into(),
            parser: Parser::Vec3 {
                center_correct: true
            },
            suggestion: Some(Suggestion::Literal(vec!["a".into(), "b".into()])),
        }
    );
    check::<play::CommandsS2c>(bytes);
    assert_eq!(
        check::<Parser>(&[58, 3, 0, 0, 0, 1, 0, 0, 0, 10]),
        Parser::Time {
            min: Some(1),
            max: Some(10)
        }
    );
}

#[test]
fn stepped_movement_flags_follow_the_vanilla_field_order() {
    // Relative movement puts the flag before the steps.
    let delta = check::<play::MoveEntityPosS2c>(&[7, 3, 1, 2, 0, 1, 0, 2, 0, 3]);
    assert!(delta.on_ground);
    assert_eq!(
        delta.delta,
        PositionDelta::Stepped {
            steps: vec![DeltaStep {
                tick_offset: VarInt(2),
                delta: [1, 2, 3]
            }],
            start_immediately: true,
        }
    );

    // Absolute movement puts it after the steps, before the rotations.
    let bytes = [
        &[7, 1, 1][..],
        &[0; 24],
        &[2, 1],
        &[0; 8],
        &90_f32.to_be_bytes(),
        &[0],
    ]
    .concat();
    let sync = check::<play::EntityPositionSyncS2c>(&bytes);
    let PositionPath::Stepped {
        steps,
        start_immediately,
    } = sync.position
    else {
        panic!("expected stepped movement")
    };
    assert!(start_immediately);
    assert_eq!(steps[0].tick_offset, VarInt(2));
    assert_eq!(sync.head_yaw, 90.0);
    assert!(!sync.on_ground);
}
