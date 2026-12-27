//! Defines chunk layers and entity layers. Chunk layers contain the chunks and
//! dimension data of a world, while entity layers contain all the Minecraft
//! entities.
//!
//! These two together are analogous to Minecraft "levels" or "worlds".

// Keep packet writes, cached bytes and failures on the same broadcast route.
macro_rules! layer_writer {
    ($ty:ty, $this:ident, $layer:expr, $threshold:expr, $send:ident, $fail:ident, $msg:expr) => {
        impl WritePacket for $ty {
            fn write_packet_fallible<P: Packet + Encode>(
                &mut self,
                packet: &P,
            ) -> anyhow::Result<()> {
                let $this = self;
                let threshold = $threshold;
                $layer.messages.$send($msg, |b| {
                    PacketWriter::new(b, threshold).write_packet_fallible(packet)
                })
            }

            fn write_packet_bytes(&mut self, bytes: &[u8]) {
                let $this = self;
                let _: Result<(), std::convert::Infallible> = $layer.messages.$send($msg, |b| {
                    b.extend_from_slice(bytes);
                    Ok(())
                });
            }

            fn on_packet_too_large(&mut self, err: chunkedge_protocol::encode::PacketTooLarge) {
                let $this = self;
                $layer.messages.$fail($msg, err);
            }
        }
    };
}

// Chunk and entity layers use the same six audience filters.
macro_rules! impl_layer_writers {
    ($layer:ident, $($threshold:ident).+, $radius:ident) => {
        layer_writer!($layer, w, w, w.$($threshold).+, send_global, fail_global, GlobalMsg::Packet);
        layer_writer!(ExceptWriter<'_>, w, w.layer, w.layer.$($threshold).+, send_global, fail_global,
            GlobalMsg::PacketExcept { except: w.except });
        layer_writer!(ViewWriter<'_>, w, w.layer, w.layer.$($threshold).+, send_local, fail_local,
            LocalMsg::PacketAt { pos: w.pos });
        layer_writer!(ViewExceptWriter<'_>, w, w.layer, w.layer.$($threshold).+, send_local, fail_local,
            LocalMsg::PacketAtExcept { pos: w.pos, except: w.except });
        layer_writer!(RadiusWriter<'_>, w, w.layer, w.layer.$($threshold).+, send_local, fail_local,
            LocalMsg::RadiusAt { center: w.center, radius_squared: w.$radius });
        layer_writer!(RadiusExceptWriter<'_>, w, w.layer, w.layer.$($threshold).+, send_local, fail_local,
            LocalMsg::RadiusAtExcept { center: w.center, radius_squared: w.$radius, except: w.except });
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
