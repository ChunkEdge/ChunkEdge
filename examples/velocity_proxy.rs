//! Minimal backend for a local Velocity proxy using modern forwarding.

use std::env;
use std::net::Ipv4Addr;

use chunkedge::prelude::*;

fn main() {
    let secret = match env::var("VELOCITY_FORWARDING_SECRET") {
        Ok(secret) => secret,
        Err(env::VarError::NotPresent) => {
            eprintln!(
                "VELOCITY_FORWARDING_SECRET is unset. Using an empty secret for local testing."
            );
            String::new()
        }
        Err(_) => panic!("VELOCITY_FORWARDING_SECRET must be valid UTF-8"),
    };
    let port = match env::var("VELOCITY_TARGET_PORT") {
        Ok(port) => port
            .parse()
            .expect("VELOCITY_TARGET_PORT must be a valid port"),
        Err(env::VarError::NotPresent) => 25565,
        Err(err) => panic!("Invalid VELOCITY_TARGET_PORT: {err}"),
    };

    App::new()
        .insert_resource(NetworkSettings {
            address: (Ipv4Addr::LOCALHOST, port).into(),
            connection_mode: ConnectionMode::Velocity {
                secret: secret.into(),
            },
            ..Default::default()
        })
        .add_plugins(DefaultPlugins)
        .add_systems(Startup, setup)
        .add_systems(Update, (init_clients, despawn_disconnected_clients))
        .run();
}

fn setup(
    mut commands: Commands,
    server: Res<Server>,
    dimensions: Res<DimensionTypeRegistry>,
    biomes: Res<BiomeRegistry>,
) {
    let mut layer = LayerBundle::new(ident!("overworld"), &dimensions, &biomes, &server);
    for z in -5..5 {
        for x in -5..5 {
            layer.chunk.insert_chunk([x, z], UnloadedChunk::new());
        }
    }
    for z in -16..16 {
        for x in -16..16 {
            layer.chunk.set_block([x, 64, z], BlockState::GRASS_BLOCK);
        }
    }
    commands.spawn(layer);
}

fn init_clients(
    mut clients: Query<
        (
            &mut EntityLayerId,
            &mut VisibleChunkLayer,
            &mut VisibleEntityLayers,
            &mut Position,
        ),
        Added<Client>,
    >,
    layers: Query<Entity, With<ChunkLayer>>,
) {
    let layer = layers.single().unwrap();
    for (mut layer_id, mut chunks, mut entities, mut position) in &mut clients {
        layer_id.0 = layer;
        chunks.0 = layer;
        entities.0.insert(layer);
        position.set([0.0, 65.0, 0.0]);
    }
}
