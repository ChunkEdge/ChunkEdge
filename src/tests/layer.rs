use std::collections::BTreeSet;

use bevy_ecs::world::EntityWorldMut;
use chunkedge_ident::ident;
use chunkedge_registry::{BiomeRegistry, DimensionTypeRegistry};
use chunkedge_server::ChunkPos;

use crate::client::{ViewDistance, VisibleChunkLayer, VisibleEntityLayers};
use crate::entity::cow::CowEntity;
use crate::entity::{EntityLayerId, Position};
use crate::layer::chunk::UnloadedChunk;
use crate::layer::{ChunkLayer, EntityLayer};
use crate::protocol::Packet;
use crate::protocol::packets::play::{
    AddEntityS2c, BlockEntityDataS2c, ForgetLevelChunkS2c, LevelChunkWithLightS2c,
    MoveEntityPosS2c, RemoveEntitiesS2c, RespawnS2c, SectionBlocksUpdateS2c,
};
use crate::testing::ScenarioSingleClient;
use crate::{BlockState, ChunkView, Despawned, Server};

#[test]
fn layer_writers_apply_exclusions_and_chunk_visibility() {
    use crate::layer::Layer;
    use crate::protocol::{WritePacket, packets::play::KeepAliveS2c};

    let ScenarioSingleClient {
        mut app,
        layer,
        client,
        mut helper,
    } = ScenarioSingleClient::new();
    app.update();
    helper.clear_received();

    fn broadcast(layer: &mut impl Layer, client: bevy_ecs::entity::Entity) {
        layer.write_packet(&KeepAliveS2c { id: 1 });
        layer
            .except_writer(client)
            .write_packet(&KeepAliveS2c { id: 2 });
        layer
            .view_writer([0, 0])
            .write_packet(&KeepAliveS2c { id: 3 });
        layer
            .view_except_writer([0, 0], client)
            .write_packet(&KeepAliveS2c { id: 4 });
        layer
            .view_writer([100, 0])
            .write_packet(&KeepAliveS2c { id: 5 });
    }

    broadcast(
        &mut *app.world_mut().get_mut::<ChunkLayer>(layer).unwrap(),
        client,
    );
    broadcast(
        &mut *app.world_mut().get_mut::<EntityLayer>(layer).unwrap(),
        client,
    );
    app.update();
    let mut ids = helper
        .collect_received()
        .0
        .iter()
        .filter(|frame| frame.id == KeepAliveS2c::ID)
        .map(|frame| frame.decode::<KeepAliveS2c>().unwrap().id)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, [1, 1, 3, 3]);
}

#[test]
fn layer_broadcasts_use_block_radii_and_include_the_boundary() {
    use crate::layer::Layer;
    use crate::protocol::{BlockPos, WritePacket, packets::play::KeepAliveS2c};

    let ScenarioSingleClient {
        mut app,
        layer,
        client,
        mut helper,
    } = ScenarioSingleClient::new();
    app.update();
    helper.clear_received();

    fn broadcast(layer: &mut impl Layer, client: bevy_ecs::entity::Entity) {
        for distance in [5, 10, 11] {
            layer
                .radius_writer(BlockPos::new(distance, 0, 0), 10)
                .write_packet(&KeepAliveS2c {
                    id: distance.into(),
                });
        }
        // These centers are outside the client's view, including negative chunks.
        for distance in [-100, 80, 101] {
            layer
                .radius_writer(BlockPos::new(distance, 0, 0), 100)
                .write_packet(&KeepAliveS2c {
                    id: distance.into(),
                });
        }
        let center = BlockPos::new(80, 0, 0);
        layer
            .radius_except_writer(center, 100, client)
            .write_packet(&KeepAliveS2c { id: 12 });
        layer
            .radius_except_writer(center, 100, bevy_ecs::entity::Entity::PLACEHOLDER)
            .write_packet(&KeepAliveS2c { id: 13 });
    }

    broadcast(
        &mut *app.world_mut().get_mut::<ChunkLayer>(layer).unwrap(),
        client,
    );
    broadcast(
        &mut *app.world_mut().get_mut::<EntityLayer>(layer).unwrap(),
        client,
    );
    app.update();
    let mut ids = helper
        .collect_received()
        .0
        .iter()
        .filter(|frame| frame.id == KeepAliveS2c::ID)
        .map(|frame| frame.decode::<KeepAliveS2c>().unwrap().id)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, [-100, -100, 5, 5, 10, 10, 13, 13, 80, 80]);
}

#[test]
fn chunk_layer_switching() {
    let ScenarioSingleClient {
        mut app,
        client: client_ent,
        mut helper,
        ..
    } = ScenarioSingleClient::new();

    let mut chunk_layer = ChunkLayer::new(
        ident!("overworld"),
        app.world().resource::<DimensionTypeRegistry>(),
        app.world().resource::<BiomeRegistry>(),
        app.world().resource::<Server>(),
    );
    chunk_layer.insert_chunk(ChunkPos::new(0, 0), UnloadedChunk::default());
    let entity_layer = EntityLayer::new(app.world().resource::<Server>());
    let dest_layer = app.world_mut().spawn((chunk_layer, entity_layer)).id();

    // Let the destination layer initialize, then discard the join traffic.
    app.update();
    helper.collect_received();

    // Move the client into the destination layer.
    let mut client = app.world_mut().entity_mut(client_ent);
    client.get_mut::<EntityLayerId>().unwrap().0 = dest_layer;
    client.get_mut::<VisibleChunkLayer>().unwrap().0 = dest_layer;
    let mut vel = client.get_mut::<VisibleEntityLayers>().unwrap();
    vel.0.clear();
    vel.0.insert(dest_layer);

    app.update();

    let recvd = helper.collect_received();

    // The respawn packet clears the client's chunk cache, so it must be sent
    // before the new chunks are sent.
    recvd.assert_count::<RespawnS2c>(1);
    recvd.assert_count::<LevelChunkWithLightS2c>(1);
    recvd.assert_order::<(RespawnS2c, LevelChunkWithLightS2c)>();
}

#[test]
fn block_create_destroy() {
    let ScenarioSingleClient {
        mut app,
        mut helper,
        layer: layer_ent,
        ..
    } = ScenarioSingleClient::new();

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    // Insert an empty chunk at (0, 0).
    layer.insert_chunk([0, 0], UnloadedChunk::new());

    // Wait until the next tick to start sending changes.
    app.update();

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    // Set some blocks.
    layer.set_block([1, 1, 1], BlockState::CHEST);
    layer.set_block([1, 2, 1], BlockState::PLAYER_HEAD);
    layer.set_block([1, 3, 1], BlockState::OAK_SIGN);

    app.update();

    {
        let recvd = helper.collect_received();

        recvd.assert_count::<SectionBlocksUpdateS2c>(1);
        recvd.assert_count::<BlockEntityDataS2c>(3)
    };

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    layer.set_block([1, 1, 1], BlockState::AIR);
    layer.set_block([1, 2, 1], BlockState::AIR);
    layer.set_block([1, 3, 1], BlockState::AIR);

    app.update();

    {
        let recvd = helper.collect_received();

        recvd.assert_count::<SectionBlocksUpdateS2c>(1);
        recvd.assert_count::<BlockEntityDataS2c>(0);
    }
}

#[test]
fn layer_chunk_view_change() {
    fn view(client: &EntityWorldMut) -> ChunkView {
        let chunk_pos = client.get::<Position>().unwrap().0.into();
        let view_dist = client.get::<ViewDistance>().unwrap().get();

        ChunkView::new(chunk_pos, view_dist)
    }

    let ScenarioSingleClient {
        mut app,
        client: client_ent,
        mut helper,
        layer: layer_ent,
    } = ScenarioSingleClient::new();

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    for z in -30..30 {
        for x in -30..30 {
            layer.insert_chunk([x, z], UnloadedChunk::new());
        }
    }

    let mut client = app.world_mut().entity_mut(client_ent);

    client.get_mut::<Position>().unwrap().set([8.0, 0.0, 8.0]);
    client.get_mut::<ViewDistance>().unwrap().set(6);

    // Tick
    app.update();
    let mut client = app.world_mut().entity_mut(client_ent);

    let mut loaded_chunks = BTreeSet::new();

    // Collect all chunks received on join.
    for f in helper.collect_received().0 {
        if f.id == LevelChunkWithLightS2c::ID {
            let LevelChunkWithLightS2c { pos, .. } = f.decode::<LevelChunkWithLightS2c>().unwrap();
            // Newly received chunk was not previously loaded.
            assert!(loaded_chunks.insert(pos), "({pos:?})");
        }
    }

    // Check that all the received chunks are in the client's view.
    for pos in view(&client).iter() {
        assert!(loaded_chunks.contains(&pos), "{pos:?}");
    }

    assert!(!loaded_chunks.is_empty());

    // Move the client to the adjacent chunk.
    client.get_mut::<Position>().unwrap().set([24.0, 0.0, 24.0]);

    // Tick
    app.update();
    let client = app.world_mut().entity_mut(client_ent);

    // For all chunks received this tick...
    for f in helper.collect_received().0 {
        match f.id {
            LevelChunkWithLightS2c::ID => {
                let LevelChunkWithLightS2c { pos, .. } = f.decode().unwrap();
                // Newly received chunk was not previously loaded.
                assert!(loaded_chunks.insert(pos), "({pos:?})");
            }
            ForgetLevelChunkS2c::ID => {
                let ForgetLevelChunkS2c { pos } = f.decode().unwrap();
                // Newly removed chunk was previously loaded.
                assert!(loaded_chunks.remove(&pos), "({pos:?})");
            }
            _ => {}
        }
    }

    // Check that all chunks loaded now are within the client's view.
    for pos in view(&client).iter() {
        assert!(loaded_chunks.contains(&pos), "{pos:?}");
    }
}

#[test]
fn chunk_viewer_count() {
    let ScenarioSingleClient {
        mut app,
        client: client_ent,
        mut helper,
        layer: layer_ent,
    } = ScenarioSingleClient::new();

    let mut client = app.world_mut().entity_mut(client_ent);

    client.get_mut::<Position>().unwrap().set([8.0, 64.0, 8.0]);
    client.get_mut::<ViewDistance>().unwrap().set(2);

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    // Create chunk at (0, 0).
    layer.insert_chunk([0, 0], UnloadedChunk::new());

    app.update(); // Tick.

    helper
        .collect_received()
        .assert_count::<LevelChunkWithLightS2c>(1);

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    assert_eq!(layer.chunk_mut([0, 0]).unwrap().viewer_count(), 1);

    // Create new chunk next to the first chunk and move the client away from it on
    // the same tick.
    layer.insert_chunk([0, 1], UnloadedChunk::new());

    let mut client = app.world_mut().entity_mut(client_ent);
    client.get_mut::<Position>().unwrap().set([100.0, 0.0, 0.0]);

    app.update(); // Tick.

    {
        let recvd = helper.collect_received();

        recvd.assert_count::<LevelChunkWithLightS2c>(1);
        recvd.assert_count::<ForgetLevelChunkS2c>(2)
    };

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    // Viewer count of both chunks should be zero.
    assert_eq!(layer.chunk([0, 0]).unwrap().viewer_count(), 0);
    assert_eq!(layer.chunk([0, 1]).unwrap().viewer_count(), 0);

    // Create a third chunk adjacent to the others.
    layer.insert_chunk([1, 0], UnloadedChunk::new());

    // Move the client back in view of all three chunks.
    let mut client = app.world_mut().entity_mut(client_ent);
    client.get_mut::<Position>().unwrap().set([8.0, 0.0, 8.0]);

    app.update(); // Tick.

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    // All three chunks should have viewer count of one.
    assert_eq!(layer.chunk_mut([0, 0]).unwrap().viewer_count(), 1);
    assert_eq!(layer.chunk_mut([1, 0]).unwrap().viewer_count(), 1);
    assert_eq!(layer.chunk_mut([0, 1]).unwrap().viewer_count(), 1);

    // Client should have received load packet for all three.
    helper
        .collect_received()
        .assert_count::<LevelChunkWithLightS2c>(3);
}

#[test]
fn entity_layer_switching() {
    let ScenarioSingleClient {
        mut app,
        client: client_ent,
        mut helper,
        layer: l1,
    } = ScenarioSingleClient::new();

    let server = app.world_mut().resource::<Server>();

    let l2 = EntityLayer::new(server);
    let l3 = EntityLayer::new(server);

    let l2 = app.world_mut().spawn(l2).id();
    let _l3 = app.world_mut().spawn(l3).id();

    // Spawn three entities and put them all on the main layer to start.

    let e1 = (CowEntity, EntityLayerId(l1));

    let e2 = (CowEntity, EntityLayerId(l1));

    let e3 = (CowEntity, EntityLayerId(l1));

    let e1 = app.world_mut().spawn(e1).id();
    let _e2 = app.world_mut().spawn(e2).id();
    let _e3 = app.world_mut().spawn(e3).id();

    app.update(); // Tick.

    // Can the client see all the new entities?
    helper.collect_received().assert_count::<AddEntityS2c>(3);

    // Move e1 to l2 and add l2 to the visible layers set.
    app.world_mut().get_mut::<EntityLayerId>(e1).unwrap().0 = l2;
    app.world_mut()
        .get_mut::<VisibleEntityLayers>(client_ent)
        .unwrap()
        .0
        .insert(l2);

    app.update(); // Tick.

    {
        let recvd = helper.collect_received();

        // Client received packets to despawn and then spawn the entity in the new
        // layer. (this could be optimized away in the future)
        recvd.assert_count::<RemoveEntitiesS2c>(1);
        recvd.assert_count::<AddEntityS2c>(1);
        recvd.assert_order::<(RemoveEntitiesS2c, AddEntityS2c)>()
    };

    // Remove the original layer from the visible layer set.
    assert!(
        app.world_mut()
            .get_mut::<VisibleEntityLayers>(client_ent)
            .unwrap()
            .0
            .remove(&l1)
    );

    app.update(); // Tick.

    // Both entities on the original layer should be removed.
    {
        let recvd = helper.collect_received();
        recvd.assert_count::<RemoveEntitiesS2c>(1)
    };

    // Despawn l2.
    app.world_mut().entity_mut(l2).insert(Despawned);

    app.update(); // Tick.

    // e1 should be removed.
    helper
        .collect_received()
        .assert_count::<RemoveEntitiesS2c>(1);

    let mut visible_entity_layers = app
        .world_mut()
        .get_mut::<VisibleEntityLayers>(client_ent)
        .unwrap();

    // l2 should be automatically removed from the visible layers set.
    assert!(!visible_entity_layers.0.contains(&e1));

    // Add back the original layer.
    assert!(visible_entity_layers.0.insert(l1));

    app.update(); // Tick.

    // e2 and e3 should be spawned.

    {
        let recvd = helper.collect_received();

        recvd.assert_count::<AddEntityS2c>(2);
    }
}

#[test]
fn entity_entering_view_spawns_before_movement_across_bvh_split() {
    use crate::protocol::entity_movement::PositionPath;
    use crate::protocol::packets::play::EntityPositionSyncS2c;

    let ScenarioSingleClient {
        mut app,
        client,
        layer,
        mut helper,
    } = ScenarioSingleClient::new();

    app.world_mut().get_mut::<Position>(client).unwrap().0.x = 528.0;
    // The distant cow forces the BVH to split. Only the second cow enters view.
    let cows = [-80.0, 432.0].map(|x| {
        app.world_mut()
            .spawn((
                CowEntity,
                Position::new([x, 0.0, 0.0]),
                EntityLayerId(layer),
            ))
            .id()
    });
    app.update();
    helper.collect_received().assert_count::<AddEntityS2c>(0);

    for cow in cows {
        app.world_mut().get_mut::<Position>(cow).unwrap().0.x += 80.0;
    }
    app.update();

    let received = helper.collect_received();
    received.assert_count::<AddEntityS2c>(1);
    received.assert_count::<EntityPositionSyncS2c>(1);
    received.assert_order::<(AddEntityS2c, EntityPositionSyncS2c)>();

    let spawn = received.first::<AddEntityS2c>();
    let movement = received.first::<EntityPositionSyncS2c>();
    assert_eq!(spawn.entity_id, movement.entity_id);
    assert_eq!(spawn.position.x, 432.0);
    assert_eq!(
        movement.position,
        PositionPath::Linear([512.0, 0.0, 0.0].into())
    );
}

#[test]
fn chunk_entity_spawn_despawn() {
    let ScenarioSingleClient {
        mut app,
        client: client_ent,
        mut helper,
        layer: layer_ent,
    } = ScenarioSingleClient::new();

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    // Insert an empty chunk at (0, 0).
    layer.insert_chunk([0, 0], UnloadedChunk::new());

    // Put an entity in the new chunk.
    let cow_ent = app
        .world_mut()
        .spawn((
            CowEntity,
            Position::new([8.0, 0.0, 8.0]),
            EntityLayerId(layer_ent),
        ))
        .id();

    app.update();

    // Client is in view of the chunk, so they should receive exactly one chunk
    // spawn packet and entity spawn packet.
    {
        let recvd = helper.collect_received();

        recvd.assert_count::<LevelChunkWithLightS2c>(1);
        recvd.assert_count::<AddEntityS2c>(1);
        recvd.assert_count::<ForgetLevelChunkS2c>(0);
        recvd.assert_count::<RemoveEntitiesS2c>(0)
    };

    // Move the entity. Client should receive entity move packet.
    app.world_mut().get_mut::<Position>(cow_ent).unwrap().0.x += 0.1;

    app.update();

    helper
        .collect_received()
        .assert_count::<MoveEntityPosS2c>(1);

    // Despawning the chunk should delete the chunk and not the entity contained
    // within.
    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    layer.remove_chunk([0, 0]).unwrap();

    app.update();

    {
        let recvd = helper.collect_received();

        recvd.assert_count::<ForgetLevelChunkS2c>(1);
        recvd.assert_count::<RemoveEntitiesS2c>(0);
        recvd.assert_count::<LevelChunkWithLightS2c>(0);
        recvd.assert_count::<AddEntityS2c>(0)
    };

    // Placing the chunk back should respawn the chunk and not the entity.

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    assert!(layer.insert_chunk([0, 0], UnloadedChunk::new()).is_none());

    app.update();

    {
        let recvd = helper.collect_received();

        recvd.assert_count::<LevelChunkWithLightS2c>(1);
        recvd.assert_count::<AddEntityS2c>(0);
        recvd.assert_count::<ForgetLevelChunkS2c>(0);
        recvd.assert_count::<RemoveEntitiesS2c>(0)
    };

    // Move player and entity away from the chunk on the same tick.

    app.world_mut().get_mut::<Position>(client_ent).unwrap().0.x = 1000.0;
    app.world_mut().get_mut::<Position>(cow_ent).unwrap().0.x = -1000.0;

    app.update();

    {
        let recvd = helper.collect_received();

        recvd.assert_count::<ForgetLevelChunkS2c>(1);
        recvd.assert_count::<RemoveEntitiesS2c>(1);
        recvd.assert_count::<LevelChunkWithLightS2c>(0);
        recvd.assert_count::<AddEntityS2c>(0)
    };

    // Put the client and entity back on the same tick.

    app.world_mut()
        .get_mut::<Position>(client_ent)
        .unwrap()
        .set([8.0, 0.0, 8.0]);
    app.world_mut()
        .get_mut::<Position>(cow_ent)
        .unwrap()
        .set([8.0, 0.0, 8.0]);

    app.update();

    {
        let recvd = helper.collect_received();

        recvd.assert_count::<LevelChunkWithLightS2c>(1);
        recvd.assert_count::<AddEntityS2c>(1);
        recvd.assert_count::<ForgetLevelChunkS2c>(0);
        recvd.assert_count::<RemoveEntitiesS2c>(0)
    };

    // Adding and removing a chunk on the same tick should have no effect on
    // the client.

    let mut layer = app.world_mut().get_mut::<ChunkLayer>(layer_ent).unwrap();

    layer.insert_chunk([0, 1], UnloadedChunk::new());
    layer.remove_chunk([0, 1]).unwrap();

    app.world_mut()
        .get_mut::<Position>(cow_ent)
        .unwrap()
        .set([24.0, 0.0, 24.0]);

    app.update();

    {
        let recvd = helper.collect_received();

        recvd.assert_count::<LevelChunkWithLightS2c>(0);
        recvd.assert_count::<AddEntityS2c>(0);
        recvd.assert_count::<ForgetLevelChunkS2c>(0);
        recvd.assert_count::<RemoveEntitiesS2c>(0)
    };
}
