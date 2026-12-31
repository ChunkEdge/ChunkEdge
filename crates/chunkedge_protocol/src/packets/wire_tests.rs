//! Packet bodies in vanilla stream codec order, without framing or packet IDs.
use chunkedge_binary::{Decode, Encode, VarInt};

use super::{configuration, play};
use crate::entity_movement::{DeltaStep, MovementSteps, PositionDelta, PositionPath, PositionStep};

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
fn command_arguments_include_the_context_key_set_id() {
    use play::commands_s2c::{NodeData, Parser};

    let context = VarInt(3);
    for (id, parser) in [
        (32, Parser::LootTable { context }),
        (31, Parser::LootPredicate { context }),
        (30, Parser::LootModifier { context }),
        (8, Parser::ContextIntProvider { context }),
        (7, Parser::ContextFloatProvider { context }),
        (50, Parser::SlotSource { context }),
    ] {
        // Root with one executable argument, followed by the root index.
        let bytes = &[2, 0, 1, 1, 6, 0, 1, b'x', id, 3, 0];
        let config = check::<configuration::CommandsS2c>(bytes);
        let play = check::<play::CommandsS2c>(bytes);
        let expected = NodeData::Argument {
            name: "x".into(),
            parser,
            suggestion: None,
        };
        assert_eq!(config.commands[1].data, expected);
        assert_eq!(play.commands[1].data, expected);
    }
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
fn stepped_movement_requires_a_destination() {
    assert!(MovementSteps::<PositionStep>::try_from(Vec::new()).is_err());
    assert!(MovementSteps::<DeltaStep>::try_from(Vec::new()).is_err());
    // Absolute stepped path, zero steps, start immediately.
    assert!(PositionPath::decode(&mut &[1, 0, 1][..]).is_err());
    // A zero relative step count still encodes a linear delta.
    let packet = check::<play::MoveEntityPosS2c>(&[7, 0, 0, 1, 0, 2, 0, 3]);
    assert_eq!(packet.delta, PositionDelta::Linear([1, 2, 3]));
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
            }]
            .try_into()
            .unwrap(),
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

#[test]
fn game_rule_edits_use_bounded_registry_entries() {
    let packet = check::<play::SetGameRuleC2s>(b"\x01\x03\x04true");
    assert_eq!(packet.entries.0[0].game_rule, play::GameRule::BlockDrops);
    assert_eq!(packet.entries.0[0].value.0, "true");
    assert!(play::SetGameRuleC2s::decode(&mut &b"\x01\x7f\x00"[..]).is_err());
    let mut bytes = vec![1, 0, 65];
    bytes.extend([b'a'; 65]);
    assert!(play::SetGameRuleC2s::decode(&mut bytes.as_slice()).is_err());
    let mut bytes = vec![0x81, 2];
    bytes.extend([0, 0].repeat(257));
    assert!(play::SetGameRuleC2s::decode(&mut bytes.as_slice()).is_err());
}

#[test]
fn mod_list_limits_identifiers_before_adding_default_namespaces() {
    use crate::custom_payload::ModList;

    check::<ModList>(b"\x01\x03a:b\x01\x03c:d\x01v");
    for (id, key, valid) in [(256, 64, true), (257, 64, false), (256, 65, false)] {
        let mut bytes = vec![1, 0x80 | (id & 127) as u8, 2];
        bytes.extend(vec![b'a'; id]);
        bytes.extend([1, key as u8]);
        bytes.extend(vec![b'b'; key]);
        bytes.push(0);
        assert_eq!(ModList::decode(&mut bytes.as_slice()).is_ok(), valid);
    }
}
