//! Defines chunk layers and entity layers. Chunk layers contain the chunks and
//! dimension data of a world, while entity layers contain all the Minecraft
//! entities.
//!
//! These two together are analogous to Minecraft "levels" or "worlds".

pub mod bvh;
pub mod chunk;
pub mod entity;
pub mod message;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
pub use chunk::ChunkLayer;
use chunkedge_entity::{InitEntitiesSet, UpdateTrackedDataSet};
use chunkedge_protocol::encode::{PacketWriter, WritePacket};
use chunkedge_protocol::{BlockPos, ChunkPos, Ident};
use chunkedge_registry::{BiomeRegistry, DimensionTypeRegistry};
use chunkedge_server_common::Server;
pub use entity::EntityLayer;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Sphere {
    center: BlockPos,
    radius: u32,
    except: Option<Entity>,
}

impl Sphere {
    fn chunk_bounds(self) -> (ChunkPos, ChunkPos) {
        let min = |v: i32| v.saturating_sub_unsigned(self.radius).div_euclid(16);
        let max = |v: i32| v.saturating_add_unsigned(self.radius).div_euclid(16);
        (
            ChunkPos::new(min(self.center.x), min(self.center.z)),
            ChunkPos::new(max(self.center.x), max(self.center.z)),
        )
    }

    pub(crate) fn includes(self, entity: Entity, pos: BlockPos) -> bool {
        if self.except == Some(entity) {
            return false;
        }
        let center = self.center;
        let dx = u64::from(center.x.abs_diff(pos.x));
        let dy = u64::from(center.y.abs_diff(pos.y));
        let dz = u64::from(center.z.abs_diff(pos.z));
        dx.pow(2)
            .saturating_add(dy.pow(2))
            .saturating_add(dz.pow(2))
            <= u64::from(self.radius).pow(2)
    }
}

pub struct LayerPlugin;

/// When entity and chunk changes are written to layers. Systems that modify
/// chunks and entities should run _before_ this. Systems that need to read
/// layer messages should run _after_ this.
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct UpdateLayersPreClientSet;

/// When layers are cleared and messages from this tick are lost. Systems that
/// read layer messages should run _before_ this.
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct UpdateLayersPostClientSet;

impl Plugin for LayerPlugin {
    fn build(&self, app: &mut App) {
        app.configure_sets(
            PostUpdate,
            (
                UpdateLayersPreClientSet
                    .after(InitEntitiesSet)
                    .after(UpdateTrackedDataSet),
                UpdateLayersPostClientSet.after(UpdateLayersPreClientSet),
            ),
        );

        chunk::build(app);
        entity::build(app);
    }
}

/// Selects which viewers of a layer receive a packet.
#[derive(Clone, Copy, Debug)]
pub enum Recipients {
    /// All viewers of the layer.
    Global,
    /// Viewers who have this chunk in view.
    View(ChunkPos),
    /// Viewers within an inclusive radius in blocks, even when the center is outside their view.
    Radius { center: BlockPos, radius: u32 },
}

/// A packet writer scoped to a layer's selected viewers.
pub struct LayerWriter<'a, L: ?Sized> {
    layer: &'a mut L,
    recipients: Recipients,
    except: Option<Entity>,
}

impl<L: Layer + ?Sized> WritePacket for LayerWriter<'_, L> {
    fn with_writer<R>(&mut self, f: impl FnOnce(&mut PacketWriter<'_>) -> R) -> R {
        self.layer.with_recipients(self.recipients, self.except, f)
    }
}

/// Both [`ChunkLayer`] and [`EntityLayer`] broadcast to all viewers by default.
/// Use the writer methods to restrict a broadcast to specific recipients.
pub trait Layer: WritePacket {
    /// Stages a batch of packets for the selected viewers.
    fn with_recipients<R>(
        &mut self,
        recipients: Recipients,
        except: Option<Entity>,
        f: impl FnOnce(&mut PacketWriter<'_>) -> R,
    ) -> R;

    /// Returns a writer for the selected viewers, optionally excluding one client.
    fn writer(&mut self, recipients: Recipients, except: Option<Entity>) -> LayerWriter<'_, Self> {
        LayerWriter {
            layer: self,
            recipients,
            except,
        }
    }

    /// Sends to every viewer except the given client.
    fn except_writer(&mut self, except: Entity) -> LayerWriter<'_, Self> {
        self.writer(Recipients::Global, Some(except))
    }

    /// Sends to viewers who have the chunk in view.
    fn view_writer(&mut self, pos: impl Into<ChunkPos>) -> LayerWriter<'_, Self> {
        self.writer(Recipients::View(pos.into()), None)
    }

    /// Sends to viewers who have the chunk in view, excluding the given client.
    fn view_except_writer(
        &mut self,
        pos: impl Into<ChunkPos>,
        except: Entity,
    ) -> LayerWriter<'_, Self> {
        self.writer(Recipients::View(pos.into()), Some(except))
    }

    /// Sends to viewers within `radius` blocks of `center`, including the boundary.
    /// The center can be outside the viewer's chunk view.
    fn radius_writer(&mut self, center: impl Into<BlockPos>, radius: u32) -> LayerWriter<'_, Self> {
        self.writer(
            Recipients::Radius {
                center: center.into(),
                radius,
            },
            None,
        )
    }

    /// Like [`Self::radius_writer`], excluding the given client.
    fn radius_except_writer(
        &mut self,
        center: impl Into<BlockPos>,
        radius: u32,
        except: Entity,
    ) -> LayerWriter<'_, Self> {
        self.writer(
            Recipients::Radius {
                center: center.into(),
                radius,
            },
            Some(except),
        )
    }
}

/// Convenience [`Bundle`] for spawning a layer entity with both [`ChunkLayer`]
/// and [`EntityLayer`] components.
#[derive(Bundle)]
pub struct LayerBundle {
    pub chunk: ChunkLayer,
    pub entity: EntityLayer,
}

impl LayerBundle {
    /// Returns a new layer bundle.
    pub fn new(
        dimension_type: Ident<&str>,
        dimensions: &DimensionTypeRegistry,
        biomes: &BiomeRegistry,
        server: &Server,
    ) -> Self {
        Self {
            chunk: ChunkLayer::new(dimension_type, dimensions, biomes, server),
            entity: EntityLayer::new(server),
        }
    }
}
