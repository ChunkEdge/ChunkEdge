//! Defines chunk layers and entity layers. Chunk layers contain the chunks and
//! dimension data of a world, while entity layers contain all the Minecraft
//! entities.
//!
//! These two together are analogous to Minecraft "levels" or "worlds".

// Keep packet writes, cached bytes and failures on the same broadcast route.
macro_rules! layer_writer {
    ($ty:ty, $this:ident, $layer:expr, $threshold:expr, $send:ident, $msg:expr) => {
        impl WritePacket for $ty {
            fn with_writer<R>(&mut self, f: impl FnOnce(&mut PacketWriter<'_>) -> R) -> R {
                let $this = self;
                $layer.messages.$send($msg, $threshold, f)
            }
        }
    };
}

// Chunk and entity layers use the same six audience filters.
macro_rules! impl_layer_writers {
    ($layer:ident, $($threshold:ident).+) => {
        layer_writer!($layer, w, w, w.$($threshold).+, send_global_packets, GlobalMsg::Packet);
        layer_writer!(ExceptWriter<'_>, w, w.layer, w.layer.$($threshold).+, send_global_packets,
            GlobalMsg::PacketExcept { except: w.except });
        layer_writer!(ViewWriter<'_>, w, w.layer, w.layer.$($threshold).+, send_local_packets,
            LocalMsg::PacketAt { pos: w.pos });
        layer_writer!(ViewExceptWriter<'_>, w, w.layer, w.layer.$($threshold).+, send_local_packets,
            LocalMsg::PacketAtExcept { pos: w.pos, except: w.except });
        layer_writer!(RadiusWriter<'_>, w, w.layer, w.layer.$($threshold).+, send_local_packets,
            LocalMsg::Sphere(Sphere { center: w.center, radius: w.radius, except: None }));
        layer_writer!(RadiusExceptWriter<'_>, w, w.layer, w.layer.$($threshold).+, send_local_packets,
            LocalMsg::Sphere(Sphere { center: w.center, radius: w.radius, except: Some(w.except) }));
    };
}

pub mod bvh;
pub mod chunk;
pub mod entity;
pub mod message;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
pub use chunk::ChunkLayer;
use chunkedge_entity::{InitEntitiesSet, UpdateTrackedDataSet};
use chunkedge_protocol::encode::WritePacket;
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

/// Common functionality for layers. Notable implementors are [`ChunkLayer`] and
/// [`EntityLayer`].
///
/// Layers support sending packets to viewers of the layer under various
/// conditions. These are the "packet writers" exposed by this trait.
///
/// Layers themselves implement the [`WritePacket`] trait. Writing directly to a
/// layer will send packets to all viewers unconditionally.
pub trait Layer: WritePacket {
    /// Packet writer returned by [`except_writer`](Self::except_writer).
    type ExceptWriter<'a>: WritePacket
    where
        Self: 'a;

    /// Packet writer returned by [`view_writer`](Self::ViewWriter).
    type ViewWriter<'a>: WritePacket
    where
        Self: 'a;

    /// Packet writer returned by
    /// [`view_except_writer`](Self::ViewExceptWriter).
    type ViewExceptWriter<'a>: WritePacket
    where
        Self: 'a;

    /// Packet writer returned by [`radius_writer`](Self::radius_writer).
    type RadiusWriter<'a>: WritePacket
    where
        Self: 'a;

    /// Packet writer returned by
    /// [`radius_except_writer`](Self::radius_except_writer).
    type RadiusExceptWriter<'a>: WritePacket
    where
        Self: 'a;

    /// Returns a packet writer which sends packets to all viewers not
    /// identified by `except`.
    fn except_writer(&mut self, except: Entity) -> Self::ExceptWriter<'_>;

    /// Returns a packet writer which sends packets to viewers in view of
    /// the chunk position `pos`.
    fn view_writer(&mut self, pos: impl Into<ChunkPos>) -> Self::ViewWriter<'_>;

    /// Returns a packet writer which sends packets to viewers in
    /// view of the chunk position `pos` and not identified by `except`.
    fn view_except_writer(
        &mut self,
        pos: impl Into<ChunkPos>,
        except: Entity,
    ) -> Self::ViewExceptWriter<'_>;

    /// Returns a packet writer which sends packets to viewers within `radius`
    /// blocks of the block position `pos`.
    fn radius_writer(&mut self, pos: impl Into<BlockPos>, radius: u32) -> Self::RadiusWriter<'_>;

    /// Returns a packet writer which sends packets to viewers within `radius`
    /// blocks of the block position `pos` and not identified by `except`.
    fn radius_except_writer(
        &mut self,
        pos: impl Into<BlockPos>,
        radius: u32,
        except: Entity,
    ) -> Self::RadiusExceptWriter<'_>;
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
