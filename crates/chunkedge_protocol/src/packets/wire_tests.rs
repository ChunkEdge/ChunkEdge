//! Packet bodies in vanilla stream codec order, without framing or packet IDs.
use super::{configuration, login, play};
use chunkedge_binary::{Decode, Encode};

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
fn login_key_and_options() {
    let mut body = vec![44];
    body.extend_from_slice(&[0x30, 0x2a, 0x30, 5, 6, 3, 0x2b, 0x65, 0x6e, 3, 0x21, 0]);
    body.extend_from_slice(&[9; 32]);
    body.extend_from_slice(&[17; 32]);
    assert_eq!(check::<login::KeyC2s>(&body).signature, [17; 32]);
    assert_eq!(
        check::<login::SetupCompressionS2c>(&[0x80, 2]).threshold.0,
        256
    );
    assert!(check::<login::ApplyOptionsS2c>(&[1]).options.encryption());
    check::<login::OptionsAppliedC2s>(&[]);
    let profile = [&[0; 16][..], &[1, b'x', 0], &[1; 16], &[2]].concat();
    assert!(
        check::<login::LoginFinishedS2c>(&profile)
            .options
            .compression()
    );
}

#[test]
fn transfer_and_mod_metadata() {
    let transfer = b"\x01h\xdd\xc7\x01\x01\x01k\x01v";
    assert_eq!(
        check::<play::TransferS2c>(transfer).properties,
        [("k", "v")]
    );
    assert_eq!(check::<configuration::TransferS2c>(transfer).port.0, 25565);
    check::<configuration::CustomPayloadC2s>(b"\x12minecraft:mod_list\x00");
    check::<play::CustomPayloadC2s>(b"\x12minecraft:mod_list\x01\x03a:b\x01\x03c:d\x01v");
    assert!(
        configuration::CustomPayloadC2s::decode(&mut &b"\x12minecraft:mod_list\x81\x40"[..])
            .is_err()
    );
}

#[test]
fn commands_use_numeric_suggestions_and_parser_options() {
    use play::commands_s2c::{NodeData, Parser, Suggestion};
    // One argument node with a centered vec3 parser and two literal suggestions.
    let bytes = &[1, 0x12, 0, 1, b'p', 61, 1, 4, 2, 1, b'a', 1, b'b', 0];
    let commands = check::<configuration::CommandsS2c>(bytes);
    assert!(
        matches!(&commands.commands[0].data,NodeData::Argument{parser:Parser::Vec3{center_correct:true},suggestion:Some(Suggestion::Literal(values)),..} if values==&["a","b"])
    );
    check::<play::CommandsS2c>(bytes);
    check::<Parser>(&[58, 3, 0, 0, 0, 1, 0, 0, 0, 10]);
}

#[test]
fn movement_and_explosion_fields() {
    use chunkedge_protocol::entity_movement::PositionDelta;
    let delta = check::<play::MoveEntityPosS2c>(&[7, 3, 1, 2, 0, 1, 0, 2, 0, 3]);
    assert!(delta.on_ground);
    assert!(matches!(
        delta.delta,
        PositionDelta::Stepped {
            start_immediately: true,
            ..
        }
    ));
    let sync = [
        &[7, 1, 1][..],
        &[0; 24],
        &[2, 1],
        &[0; 8],
        &90_f32.to_be_bytes(),
        &[1],
    ]
    .concat();
    assert_eq!(check::<play::EntityPositionSyncS2c>(&sync).head_yaw, 90.0);
    check::<play::AddEntityMotionS2c>(&[7, 0]);
    check::<play::ExplodeS2c>(&[0; 35]);
}
