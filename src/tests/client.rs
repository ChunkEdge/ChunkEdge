use chunkedge_ident::ident;
use chunkedge_registry::TagsRegistry;
use chunkedge_server::entity::EntityManager;
use chunkedge_server::protocol::movement_flags::MovementFlags;

use crate::abilities::PlayerAbilitiesFlags;
use crate::client::Client;
use crate::entity::EntityId;
use crate::entity::avatar::PlayerModeCustomisation;
use crate::layer::ChunkLayer;
use crate::layer::chunk::UnloadedChunk;
use crate::math::DVec3;
use crate::protocol::packets::play::{
    AcceptTeleportationC2s, LoginS2c, MoveEntityPosS2c, MovePlayerPosRotC2s, PlayerCombatKillS2c,
    PlayerPositionS2c, SetEntityDataS2c, UpdateTagsS2c,
};
use crate::protocol::{Packet, VarInt};
use crate::testing::{ScenarioSingleClient, create_mock_client};
use crate::{ChunkPos, GameMode};

#[test]
fn client_teleport_and_move() {
    let ScenarioSingleClient {
        mut app,
        helper: mut helper_1,
        layer: layer_ent,
        ..
    } = ScenarioSingleClient::new();

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    for z in -10..10 {
        for x in -10..10 {
            layer.insert_chunk(ChunkPos::new(x, z), UnloadedChunk::new());
        }
    }

    let (mut bundle, mut helper_2) = create_mock_client(
        "other",
        &mut app.world_mut().resource_mut::<EntityManager>(),
    );

    bundle.layer.0 = layer_ent;
    bundle.visible_chunk_layer.0 = layer_ent;
    bundle.visible_entity_layers.0.insert(layer_ent);

    app.world_mut().spawn(bundle);

    app.update();

    // Client received an initial teleport.
    helper_1
        .collect_received()
        .assert_count::<PlayerPositionS2c>(1);

    // Confirm the initial teleport from the server.
    helper_1.send(&AcceptTeleportationC2s {
        teleport_id: 0.into(),
        position: DVec3::ZERO,
        yaw: 0.0,
        pitch: 0.0,
    });

    // Move a little.
    helper_1.send(&MovePlayerPosRotC2s {
        position: DVec3::new(1.0, 0.0, 0.0),
        yaw: 0.0,
        pitch: 0.0,
        flags: MovementFlags::new().with_on_ground(true),
    });

    app.update();

    // Check that the other client saw the client moving.
    helper_2
        .collect_received()
        .assert_count::<MoveEntityPosS2c>(1);
}

#[test]
fn client_gamemode_changed_ability() {
    let mut scenario = ScenarioSingleClient::new();

    *scenario
        .app
        .world_mut()
        .get_mut::<GameMode>(scenario.client)
        .unwrap() = GameMode::Creative;

    scenario.app.update();

    let abilities = scenario
        .app
        .world_mut()
        .get::<PlayerAbilitiesFlags>(scenario.client)
        .unwrap();

    assert!(abilities.allow_flying());
    assert!(abilities.instant_break());
    assert!(abilities.invulnerable());

    *scenario
        .app
        .world_mut()
        .get_mut::<GameMode>(scenario.client)
        .unwrap() = GameMode::Adventure;

    scenario.app.update();

    let abilities = scenario
        .app
        .world_mut()
        .get::<PlayerAbilitiesFlags>(scenario.client)
        .unwrap();

    assert!(!abilities.allow_flying());
    assert!(!abilities.instant_break());
    assert!(!abilities.invulnerable());
}

#[test]
// Regression test for a scheduling race where derived player tracked data
// could be updated after tracked-data serialization during the initial join.
// That left a SetEntityDataS2c packet to be emitted on the next tick, which
// made tests that expected no unrelated packets after join flaky.
fn client_does_not_emit_delayed_tracked_data_after_initial_join() {
    let ScenarioSingleClient {
        mut app,
        mut helper,
        ..
    } = ScenarioSingleClient::new();

    app.update();
    helper.clear_received();

    app.update();

    helper
        .collect_received()
        .assert_count::<SetEntityDataS2c>(0);
}

#[test]
fn client_knows_itself_by_its_entity_id() {
    let ScenarioSingleClient {
        mut app,
        client,
        mut helper,
        ..
    } = ScenarioSingleClient::new();

    app.update();
    let entity_id = app.world().get::<EntityId>(client).unwrap().get();
    assert_ne!(entity_id, 0, "ID 0 means unassigned to the client");

    let recvd = helper.collect_received();
    recvd.assert_count::<LoginS2c>(1);
    assert_eq!(recvd.first::<LoginS2c>().entity_id, entity_id);

    app.world_mut()
        .get_mut::<Client>(client)
        .unwrap()
        .kill("test");
    app.update();

    let recvd = helper.collect_received();
    recvd.assert_count::<PlayerCombatKillS2c>(1);
    assert_eq!(
        recvd.first::<PlayerCombatKillS2c>().player_id,
        VarInt(entity_id)
    );
}

#[test]
// Regression test: the extracted default for the model-part mask was 127
// (taken from a mannequin), so a player showing every skin layer had that
// value dropped from its initial tracked data and others saw no layers.
fn client_skin_layers_are_sent_to_other_clients() {
    let ScenarioSingleClient {
        mut app,
        mut helper,
        layer: layer_ent,
        ..
    } = ScenarioSingleClient::new();

    app.update();
    helper.clear_received();

    let (mut bundle, _helper_2) = create_mock_client(
        "other",
        &mut app.world_mut().resource_mut::<EntityManager>(),
    );
    bundle.layer.0 = layer_ent;
    bundle.visible_chunk_layer.0 = layer_ent;
    bundle.visible_entity_layers.0.insert(layer_ent);
    bundle.player_model_parts = PlayerModeCustomisation(0x7f);
    let other = app.world_mut().spawn(bundle).id();

    app.update();

    let other_id = app.world().get::<EntityId>(other).unwrap().get();
    let recvd = helper.collect_received();
    let sent_all_layers = recvd
        .0
        .iter()
        .filter(|frame| frame.id == SetEntityDataS2c::ID)
        .map(|frame| frame.decode::<SetEntityDataS2c>().unwrap())
        .filter(|pkt| pkt.entity_id.0 == other_id)
        // Index 16 (Avatar model parts), byte serializer (0), every layer.
        .any(|pkt| pkt.tracked_values.0.windows(3).any(|w| w == [16, 0, 0x7f]));

    assert!(sent_all_layers, "model-part mask missing from tracked data");
}

#[test]
fn runtime_tag_updates_reach_existing_and_joining_clients_once() {
    let ScenarioSingleClient {
        mut app,
        mut helper,
        layer,
        ..
    } = ScenarioSingleClient::new();
    app.update();
    helper.collect_received().assert_count::<UpdateTagsS2c>(1);

    let (mut client, mut joining) = create_mock_client(
        "joining",
        &mut app.world_mut().resource_mut::<EntityManager>(),
    );
    client.layer.0 = layer;
    client.visible_chunk_layer.0 = layer;
    client.visible_entity_layers.0.insert(layer);
    app.world_mut().spawn(client);

    let block = ident!("block");
    let tag = ident!("test:blocks");
    let mut tags = app.world_mut().resource_mut::<TagsRegistry>();
    tags.registries
        .get_mut(block.as_str())
        .unwrap()
        .insert(tag.into(), vec![VarInt(1), VarInt(2)]);
    app.update();

    let joined = joining.collect_received();
    joined.assert_count::<LoginS2c>(1);
    joined.assert_order::<(LoginS2c, UpdateTagsS2c)>();
    for packets in [helper.collect_received(), joined] {
        packets.assert_count::<UpdateTagsS2c>(1);
        let update = packets.first::<UpdateTagsS2c>();
        assert_eq!(
            update.groups[block.as_str()][tag.as_str()],
            [VarInt(1), VarInt(2)]
        );
    }

    app.update();
    for client in [&mut helper, &mut joining] {
        client.collect_received().assert_count::<UpdateTagsS2c>(0);
    }

    app.world_mut()
        .resource_mut::<TagsRegistry>()
        .registries
        .get_mut(block.as_str())
        .unwrap()
        .remove(tag.as_str());
    app.update();
    for client in [&mut helper, &mut joining] {
        let packets = client.collect_received();
        packets.assert_count::<UpdateTagsS2c>(1);
        let update = packets.first::<UpdateTagsS2c>();
        assert!(!update.groups[block.as_str()].contains_key(tag.as_str()));
    }

    app.world_mut()
        .resource_mut::<TagsRegistry>()
        .registries
        .remove(block.as_str());
    app.update();
    let packets = helper.collect_received();
    let update = packets.first::<UpdateTagsS2c>();
    assert!(update.groups[block.as_str()].values().all(Vec::is_empty));
}

#[test]
fn unknown_tag_groups_never_reach_the_client_or_later_clears() {
    let ScenarioSingleClient {
        mut app,
        mut helper,
        ..
    } = ScenarioSingleClient::new();
    app.update();
    helper.clear_received();

    let unknown = ident!("test:missing");
    let empty = ident!("memory_module_type");
    let tag = ident!("test:first");
    let mut tags = app.world_mut().resource_mut::<TagsRegistry>();
    for key in [unknown, empty] {
        tags.registries
            .entry(key.into())
            .or_default()
            .insert(tag.into(), vec![VarInt(0)]);
    }
    app.update();
    let packets = helper.collect_received();
    let update = packets.first::<UpdateTagsS2c>();
    assert!(!update.groups.contains_key(unknown.as_str()));
    assert_eq!(update.groups[empty.as_str()][tag.as_str()], [VarInt(0)]);

    let mut tags = app.world_mut().resource_mut::<TagsRegistry>();
    assert!(!tags.registries.contains_key(unknown.as_str()));
    tags.registries.remove(empty.as_str());
    app.update();
    let packets = helper.collect_received();
    let update = packets.first::<UpdateTagsS2c>();
    assert!(!update.groups.contains_key(unknown.as_str()));
    assert!(update.groups[empty.as_str()].is_empty());
}

#[test]
fn large_biome_update_reaches_the_client_in_multiple_frames() {
    use crate::client::ViewDistance;
    use crate::protocol::packets::play::ChunksBiomesS2c;
    use crate::{BiomePos, ChunkView, CompressionThreshold};
    use chunkedge_registry::BiomeRegistry;

    let ScenarioSingleClient {
        mut app,
        client,
        layer,
        mut helper,
    } = ScenarioSingleClient::with_compression(CompressionThreshold(-1));
    app.world_mut()
        .entity_mut(client)
        .insert(ViewDistance::new(10));
    let mut positions = ChunkView::new(ChunkPos::new(0, 0), 10)
        .iter()
        .take(170)
        .collect::<Vec<_>>();
    {
        let mut chunks = app.world_mut().get_mut::<ChunkLayer>(layer).unwrap();
        for &pos in &positions {
            chunks.insert_chunk(pos, UnloadedChunk::new());
        }
    }
    app.update();
    helper.clear_received();

    // Two biomes per section in 170 overworld chunks exceed one frame.
    let biome = app
        .world()
        .resource::<BiomeRegistry>()
        .index_of(ident!("desert"))
        .unwrap();
    let mut chunks = app.world_mut().get_mut::<ChunkLayer>(layer).unwrap();
    for pos in &positions {
        for y in (-64..320).step_by(16) {
            chunks
                .set_biome(BiomePos::new(pos.x * 16, y, pos.z * 16), biome)
                .unwrap();
        }
    }
    app.update();
    assert!(app.world().get::<Client>(client).is_some());
    let mut received = Vec::new();
    let mut count = 0;
    for frame in helper.collect_received().0 {
        if frame.id == ChunksBiomesS2c::ID {
            count += 1;
            let packet = frame.decode::<ChunksBiomesS2c>().unwrap();
            received.extend(packet.chunks.iter().map(|chunk| chunk.pos));
        }
    }
    assert!(count > 1);
    received.sort_unstable_by_key(|pos| (pos.x, pos.z));
    positions.sort_unstable_by_key(|pos| (pos.x, pos.z));
    assert_eq!(received, positions);
}

fn oversized_packet() -> SetEntityDataS2c<'static> {
    static DATA: [u8; crate::protocol::MAX_PACKET_SIZE as usize] =
        [0; crate::protocol::MAX_PACKET_SIZE as usize];
    SetEntityDataS2c {
        entity_id: VarInt(1),
        tracked_values: chunkedge_binary::RawBytes(&DATA),
    }
}

#[test]
fn failed_login_discards_queued_play_packets() {
    use crate::protocol::{Ident, WritePacket, packets::play::KeepAliveS2c};
    use chunkedge_server::spawn::DeathLocation;

    let ScenarioSingleClient {
        mut app,
        client,
        mut helper,
        ..
    } = ScenarioSingleClient::new();
    let mut entity = app.world_mut().entity_mut(client);
    entity
        .get_mut::<Client>()
        .unwrap()
        .write_packet(&KeepAliveS2c { id: 1 });
    let dimension = Ident::new(format!("test:{}", "a".repeat(32768))).unwrap();
    entity.insert(DeathLocation(Some((dimension.into(), Default::default()))));

    app.update();
    assert!(app.world().get::<Client>(client).is_none());
    assert!(helper.collect_received().0.is_empty());
}

#[test]
fn oversized_packet_allows_explicit_recovery() {
    use crate::protocol::WritePacket;
    let ScenarioSingleClient {
        mut app, client, ..
    } = ScenarioSingleClient::new();
    app.update();
    let mut sender = app.world_mut().get_mut::<Client>(client).unwrap();
    assert!(sender.write_packet_fallible(&oversized_packet()).is_err());
    app.update();
    app.world_mut()
        .get_mut::<Client>(client)
        .unwrap()
        .write_packet(&oversized_packet());
    app.update();
    assert!(app.world().get::<Client>(client).is_none());
}

#[test]
fn oversized_broadcast_only_disconnects_intended_viewers() {
    use crate::layer::{EntityLayer, Layer};
    use crate::protocol::WritePacket;
    use crate::protocol::packets::play::KeepAliveS2c;
    let ScenarioSingleClient {
        mut app,
        client,
        layer,
        ..
    } = ScenarioSingleClient::new();
    let (mut bundle, _helper) = create_mock_client(
        "other",
        &mut app.world_mut().resource_mut::<EntityManager>(),
    );
    bundle.layer.0 = layer;
    bundle.visible_chunk_layer.0 = layer;
    bundle.visible_entity_layers.0.insert(layer);
    let other = app.world_mut().spawn(bundle).id();
    app.update();

    let mut chunks = app.world_mut().get_mut::<ChunkLayer>(layer).unwrap();
    let mut writer = chunks.except_writer(client);
    writer.write_packet(&KeepAliveS2c { id: 1 });
    writer.write_packet(&oversized_packet());
    writer.write_packet(&KeepAliveS2c { id: 2 });
    app.update();
    assert!(app.world().get::<Client>(other).is_none());
    assert!(app.world().get::<Client>(client).is_some());

    app.world_mut()
        .get_mut::<EntityLayer>(layer)
        .unwrap()
        .view_writer(ChunkPos::new(0, 0))
        .write_packet(&oversized_packet());
    app.update();
    assert!(app.world().get::<Client>(client).is_none());
}

#[test]
fn radius_failures_outside_view_only_reach_recipients_in_range() {
    use crate::layer::{EntityLayer, Layer};
    use crate::protocol::{BlockPos, WritePacket};

    let ScenarioSingleClient {
        mut app,
        client,
        layer,
        ..
    } = ScenarioSingleClient::new();
    app.update();
    let center = BlockPos::new(80, 0, 0);
    app.world_mut()
        .get_mut::<ChunkLayer>(layer)
        .unwrap()
        .radius_writer(center, 79)
        .write_packet(&oversized_packet());
    app.update();
    assert!(app.world().get::<Client>(client).is_some());

    app.world_mut()
        .get_mut::<EntityLayer>(layer)
        .unwrap()
        .radius_writer(center, 100)
        .write_packet(&oversized_packet());
    app.update();
    assert!(app.world().get::<Client>(client).is_none());
}

#[test]
fn oversized_cached_tags_disconnect_viewers() {
    let ScenarioSingleClient {
        mut app, client, ..
    } = ScenarioSingleClient::new();
    app.update();
    let mut tags = app.world_mut().resource_mut::<TagsRegistry>();
    tags.registries
        .get_mut(ident!("block").as_str())
        .unwrap()
        .insert(
            ident!("test:large").into(),
            vec![VarInt(1); crate::protocol::MAX_PACKET_SIZE as usize],
        );
    app.update();
    assert!(app.world().get::<Client>(client).is_none());
}

#[test]
fn oversized_chunk_field_disconnects_client() {
    use crate::protocol::WritePacket;
    use crate::protocol::packets::play::LevelChunkWithLightS2c;

    let ScenarioSingleClient {
        mut app, client, ..
    } = ScenarioSingleClient::with_compression(crate::protocol::CompressionThreshold(256));
    app.update();
    // Both frames compress well below the frame limit. Only the field length differs.
    let data = vec![0; 2_097_153];
    let mut packet = LevelChunkWithLightS2c {
        pos: ChunkPos::new(0, 0),
        blocks_and_biomes: chunkedge_binary::Bounded(&data[..2_097_152]),
        heightmaps: Default::default(),
        block_entities: Default::default(),
        sky_light_mask: Default::default(),
        block_light_mask: Default::default(),
        empty_sky_light_mask: Default::default(),
        empty_block_light_mask: Default::default(),
        sky_light_arrays: Default::default(),
        block_light_arrays: Default::default(),
    };
    app.world_mut()
        .get_mut::<Client>(client)
        .unwrap()
        .write_packet(&packet);
    app.update();
    packet.blocks_and_biomes = chunkedge_binary::Bounded(&data);
    app.world_mut()
        .get_mut::<Client>(client)
        .unwrap()
        .write_packet(&packet);
    app.update();
    assert!(app.world().get::<Client>(client).is_none());
}
