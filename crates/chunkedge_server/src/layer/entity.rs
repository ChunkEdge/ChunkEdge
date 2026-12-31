use std::collections::BTreeSet;
use std::collections::hash_map::Entry;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use chunkedge_entity::query::UpdateEntityQuery;
use chunkedge_entity::{EntityId, EntityLayerId, OldEntityLayerId, OldPosition, Position};
use chunkedge_protocol::encode::{PacketWriter, WritePacket};
use chunkedge_protocol::{ChunkPos, CompressionThreshold};
use chunkedge_server_common::{Despawned, Server};
use rustc_hash::FxHashMap;

use super::bvh::GetChunkPos;
use super::message::Messages;
use super::{Layer, Recipients, UpdateLayersPostClientSet, UpdateLayersPreClientSet};
use crate::client::Client;

/// A [`Component`] containing Minecraft entities.
#[derive(Component, Debug)]
pub struct EntityLayer {
    messages: EntityLayerMessages,
    entities: FxHashMap<ChunkPos, BTreeSet<Entity>>,
    threshold: CompressionThreshold,
}

type EntityLayerMessages = Messages<GlobalMsg, LocalMsg>;

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum GlobalMsg {
    /// This layer was despawned and should be removed from the set of visible
    /// entity layers. Message data is empty.
    DespawnLayer,
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
// NOTE: Variant order is significant. Despawns should be ordered before spawns.
pub(crate) enum LocalMsg {
    /// Despawn entities if the client is not already viewing `dest_layer`.
    /// Message data is the serialized form of `EntityId`.
    DespawnEntity { pos: ChunkPos, dest_layer: Entity },
    /// Despawn entities if the client is not in view of `dest_pos`. Message
    /// data is the serialized form of `EntityId`.
    DespawnEntityTransition { pos: ChunkPos, dest_pos: ChunkPos },
    /// Spawn entities if the client is not already viewing `src_layer`. Message
    /// data is the serialized form of [`Entity`].
    SpawnEntity { pos: ChunkPos, src_layer: Entity },
    /// Spawn entities if the client is not in view of `src_pos`. Message data
    /// is the serialized form of [`Entity`].
    SpawnEntityTransition { pos: ChunkPos, src_pos: ChunkPos },
}

impl GetChunkPos for LocalMsg {
    fn chunk_pos(&self) -> ChunkPos {
        match *self {
            LocalMsg::SpawnEntity { pos, .. } => pos,
            LocalMsg::SpawnEntityTransition { pos, .. } => pos,
            LocalMsg::DespawnEntity { pos, .. } => pos,
            LocalMsg::DespawnEntityTransition { pos, .. } => pos,
        }
    }
}

impl EntityLayer {
    /// Creates a new entity layer.
    pub fn new(server: &Server) -> Self {
        Self {
            messages: Messages::new(),
            entities: Default::default(),
            threshold: server.compression_threshold(),
        }
    }

    /// Returns an iterator over all entities contained within the given chunk
    /// position in this layer.
    pub fn entities_at<P: Into<ChunkPos>>(
        &self,
        pos: P,
    ) -> impl Iterator<Item = Entity> + Clone + '_ {
        self.entities
            .get(&pos.into())
            .into_iter()
            .flat_map(|entities| entities.iter().copied())
    }

    pub(crate) fn messages(&self) -> &EntityLayerMessages {
        &self.messages
    }
}

impl Layer for EntityLayer {
    fn with_recipients<R>(
        &mut self,
        recipients: Recipients,
        except: Option<Entity>,
        f: impl FnOnce(&mut PacketWriter<'_>) -> R,
    ) -> R {
        self.messages
            .send_packets(self.threshold, recipients, except, f)
    }
}

impl WritePacket for EntityLayer {
    fn with_writer<R>(&mut self, f: impl FnOnce(&mut PacketWriter<'_>) -> R) -> R {
        self.with_recipients(Recipients::Global, None, f)
    }
}

pub(super) fn build(app: &mut App) {
    app.add_systems(
        PostUpdate,
        (
            (
                change_entity_positions,
                send_entity_update_messages,
                send_layer_despawn_messages,
                ready_entity_layers,
            )
                .chain()
                .in_set(UpdateLayersPreClientSet),
            unready_entity_layers.in_set(UpdateLayersPostClientSet),
        ),
    );
}

fn change_entity_positions(
    entities: Query<
        (
            Entity,
            &EntityId,
            &Position,
            &OldPosition,
            &EntityLayerId,
            &OldEntityLayerId,
            Has<Despawned>,
        ),
        Or<(Changed<Position>, Changed<EntityLayerId>, With<Despawned>)>,
    >,
    mut layers: Query<&mut EntityLayer>,
) {
    for (entity, entity_id, pos, old_pos, layer_id, old_layer_id, despawned) in &entities {
        let chunk_pos = ChunkPos::from(pos.0);
        let old_chunk_pos = ChunkPos::from(old_pos.get());

        if despawned {
            // Entity was deleted. Remove it from the layer.

            if let Ok(old_layer) = layers.get_mut(layer_id.0) {
                let old_layer = old_layer.into_inner();

                if let Entry::Occupied(mut old_cell) = old_layer.entities.entry(old_chunk_pos)
                    && old_cell.get_mut().remove(&entity)
                {
                    old_layer.messages.send_before_packets(
                        LocalMsg::DespawnEntity {
                            pos: old_chunk_pos,
                            dest_layer: Entity::PLACEHOLDER,
                        },
                        |b| b.extend_from_slice(&entity_id.get().to_ne_bytes()),
                    );

                    if old_cell.get().is_empty() {
                        old_cell.remove();
                    }
                }
            }
        } else if old_layer_id != layer_id {
            // Entity changed their layer. Remove it from old layer and insert it in the new
            // layer.

            if let Ok(old_layer) = layers.get_mut(old_layer_id.get()) {
                let old_layer = old_layer.into_inner();

                if let Entry::Occupied(mut old_cell) = old_layer.entities.entry(old_chunk_pos)
                    && old_cell.get_mut().remove(&entity)
                {
                    old_layer.messages.send_before_packets(
                        LocalMsg::DespawnEntity {
                            pos: old_chunk_pos,
                            dest_layer: layer_id.0,
                        },
                        |b| b.extend_from_slice(&entity_id.get().to_ne_bytes()),
                    );

                    if old_cell.get().is_empty() {
                        old_cell.remove();
                    }
                }
            }

            if let Ok(mut layer) = layers.get_mut(layer_id.0)
                && layer.entities.entry(chunk_pos).or_default().insert(entity)
            {
                layer.messages.send_before_packets(
                    LocalMsg::SpawnEntity {
                        pos: chunk_pos,
                        src_layer: old_layer_id.get(),
                    },
                    |b| b.extend_from_slice(&entity.to_bits().to_ne_bytes()),
                );
            }
        } else if chunk_pos != old_chunk_pos {
            // Entity changed their chunk position without changing layers. Remove it from
            // old cell and insert it in the new cell.

            if let Ok(mut layer) = layers.get_mut(layer_id.0) {
                if let Entry::Occupied(mut old_cell) = layer.entities.entry(old_chunk_pos)
                    && old_cell.get_mut().remove(&entity)
                {
                    layer.messages.send_before_packets(
                        LocalMsg::DespawnEntityTransition {
                            pos: old_chunk_pos,
                            dest_pos: chunk_pos,
                        },
                        |b| b.extend_from_slice(&entity_id.get().to_ne_bytes()),
                    );
                }

                if layer.entities.entry(chunk_pos).or_default().insert(entity) {
                    layer.messages.send_before_packets(
                        LocalMsg::SpawnEntityTransition {
                            pos: chunk_pos,
                            src_pos: old_chunk_pos,
                        },
                        |b| b.extend_from_slice(&entity.to_bits().to_ne_bytes()),
                    );
                }
            }
        }
    }
}

fn send_entity_update_messages(
    entities: Query<(Entity, UpdateEntityQuery, Has<Client>), Without<Despawned>>,
    mut layers: Query<&mut EntityLayer>,
) {
    for layer in &mut layers {
        let layer = layer.into_inner();

        for cell in layer.entities.values_mut() {
            for &entity in cell.iter() {
                if let Ok((entity, update, is_client)) = entities.get(entity) {
                    let chunk_pos = ChunkPos::from(update.pos.0);

                    // Send the update packets to all viewers. If the entity being updated is a
                    // client, then we need to be careful to exclude the client itself from
                    // receiving the update packets.
                    layer.messages.send_packets(
                        layer.threshold,
                        Recipients::View(chunk_pos),
                        is_client.then_some(entity),
                        |batch| update.write_update_packets(batch),
                    );
                } else {
                    panic!(
                        "Entity {entity:?} was not properly removed from entity layer. Did you \
                         forget to use the `Despawned` component?"
                    );
                }
            }
        }
    }
}

fn send_layer_despawn_messages(mut layers: Query<&mut EntityLayer, With<Despawned>>) {
    for mut layer in &mut layers {
        layer.messages.send_global(GlobalMsg::DespawnLayer);
    }
}

fn ready_entity_layers(mut layers: Query<&mut EntityLayer>) {
    for mut layer in &mut layers {
        layer.messages.ready();
    }
}

fn unready_entity_layers(mut layers: Query<&mut EntityLayer>) {
    for mut layer in &mut layers {
        layer.messages.unready();
    }
}
