#![doc = include_str!("../README.md")]
#![allow(deprecated)] // TODO: update aes library

/// Used only by macros. Not public API.
#[doc(hidden)]
pub mod __private {
    pub use anyhow::{Context, Result, anyhow, bail, ensure};

    pub use crate::Packet;
}

extern crate self as chunkedge_protocol;

pub mod block_pos;
pub mod chunk_pos;
pub mod chunk_section_pos;
pub mod custom_payload;
pub mod decode;
mod difficulty;
mod direction;
pub mod encode;
pub mod entity_movement;
pub mod game_mode;
mod global_pos;
mod hand;
pub mod lp_vec3;
pub mod movement_flags;
pub mod packets;
pub mod profile;
mod sign_text_slot;
pub mod sound;

use std::io::Write;

pub use anyhow;
use anyhow::Context;
/// Biome cells use the same coordinates as blocks.
pub type BiomePos = BlockPos;
pub use block::{BlockKind, BlockState};
pub use block_pos::BlockPos;
pub use bytes;
pub use chunk_pos::ChunkPos;
pub use chunk_section_pos::ChunkSectionPos;
use chunkedge_binary::Encode;
pub use chunkedge_binary::array::FixedArray;
pub use chunkedge_binary::bit_set::{FixedBitSet, VariableBitSet};
pub use chunkedge_binary::byte_angle::ByteAngle;
pub use chunkedge_binary::{
    Either, IDSet, IdOr, IntoTextComponent, OptionalVarInt, TextComponent, VarInt,
    VarIntDecodeError, VarLong,
};
pub use chunkedge_generated::registry_id::RegistryId;
pub use chunkedge_generated::{block, packet_id, status_effects};
pub use chunkedge_ident as ident;
pub use chunkedge_ident::Ident;
pub use chunkedge_item::{ItemKind, ItemStack, ItemStackTemplate};
pub use chunkedge_math as math;
pub use chunkedge_nbt as nbt;
use chunkedge_protocol_macros::Packet;
pub use chunkedge_text as text;
pub use decode::PacketDecoder;
use derive_more::{From, Into};
pub use difficulty::Difficulty;
pub use direction::Direction;
pub use encode::{PacketEncoder, WritePacket};
pub use game_mode::GameMode;
pub use global_pos::GlobalPos;
pub use hand::Hand;
pub use ident::ident;
pub use lp_vec3::LpVec3;
pub use packets::play::level_particles_s2c::Particle;
use serde::{Deserialize, Serialize};
pub use sign_text_slot::SignTextSlot;
pub use sound::Sound;
pub use text::{JsonText, Text};
pub use uuid;

/// The maximum number of bytes in a single Minecraft packet.
pub const MAX_PACKET_SIZE: i32 = 2_i32.pow(21) - 1; // (the maximum that can be sent in a 3-byte VarInt)

// Vanilla allows up to 8 MiB before compression. The framed packet must still
// fit in a three-byte VarInt after compression.
#[cfg(feature = "compression")]
pub(crate) const MAX_UNCOMPRESSED_SIZE: usize = 8 * 1024 * 1024;

/// The Minecraft protocol version this library currently targets.
pub const PROTOCOL_VERSION: i32 = 778;

/// The stringified name of the Minecraft version this library currently
/// targets.
pub const MINECRAFT_VERSION: &str = "26.4";

/// How large a packet should be before it is compressed by the packet encoder.
///
/// If the inner value is >= 0, then packets with encoded lengths >= to this
/// value will be compressed. If the value is negative, then compression is
/// disabled and no packets are compressed.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, From, Into)]
pub struct CompressionThreshold(pub i32);

impl CompressionThreshold {
    /// No compression.
    pub const DEFAULT: Self = Self(-1);
}

/// No compression.
impl Default for CompressionThreshold {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Types considered to be Minecraft packets.
///
/// In serialized form, a packet begins with a [`VarInt`] packet ID followed by
/// the body of the packet. If present, the implementations of [`Encode`] and
/// [`chunkedge_binary::Decode`] on `Self` are expected to only encode/decode
/// the _body_ of this packet without the leading ID.
pub trait Packet: std::fmt::Debug {
    /// The leading `VarInt` ID of this packet.
    const ID: i32;
    /// The name of this packet for debugging purposes.
    const NAME: &'static str;
    /// The side this packet is intended for.
    const SIDE: PacketSide;
    /// The state in which this packet is used.
    const STATE: PacketState;

    /// Encodes this packet's `VarInt` ID first, followed by the packet's body.
    fn encode_with_id(&self, mut w: impl Write) -> anyhow::Result<()>
    where
        Self: Encode,
    {
        VarInt(Self::ID)
            .encode(&mut w)
            .context("failed to encode packet ID")?;

        self.encode(w).map_err(|err| {
            if let Some(&bound) = err.downcast_ref::<chunkedge_binary::BoundExceeded>() {
                err.context(encode::PacketTooLarge {
                    packet: Self::NAME,
                    size: bound.size,
                    limit: bound.limit,
                    unit: bound.unit,
                })
            } else {
                err
            }
        })
    }
}

/// The side a packet is intended for.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum PacketSide {
    /// Server -> Client
    Clientbound,
    /// Client -> Server
    Serverbound,
}

/// The state in  which a packet is used.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum PacketState {
    Handshake,
    Status,
    Login,
    Configuration,
    Play,
}

#[allow(dead_code)]
#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use bytes::BytesMut;
    // use crate::{Packet, PacketSide};
    use chunkedge_binary::{Decode, Encode, VarInt, VarLong};
    use chunkedge_item::{ItemKind, ItemStack};
    use chunkedge_protocol_macros::Packet;

    use super::*;
    use crate::Ident;
    use crate::block_pos::BlockPos;
    use crate::decode::PacketDecoder;
    use crate::encode::PacketEncoder;
    use crate::hand::Hand;
    use crate::text::{IntoText, Text};

    #[derive(Encode, Decode, Packet, Debug)]
    #[packet(id = 1, side = PacketSide::Clientbound)]
    struct RegularStruct {
        foo: i32,
        bar: bool,
        baz: f64,
    }

    #[derive(Encode, Decode, Packet, Debug)]
    #[packet(id = 2, side = PacketSide::Clientbound)]
    struct UnitStruct;

    #[derive(Encode, Decode, Packet, Debug)]
    #[packet(id = 3, side = PacketSide::Clientbound)]
    struct EmptyStruct;

    #[derive(Encode, Decode, Packet, Debug)]
    #[packet(id = 4, side = PacketSide::Clientbound)]
    struct TupleStruct(i32, bool, f64);

    #[derive(Encode, Decode, Packet, Debug)]
    #[packet(id = 5, side = PacketSide::Clientbound)]
    struct StructWithGenerics<'z, T = ()> {
        foo: &'z str,
        bar: T,
    }

    #[derive(Encode, Decode, Packet, Debug)]
    #[packet(id = 6, side = PacketSide::Clientbound)]
    struct TupleStructWithGenerics<'z, T = ()>(&'z str, i32, T);

    #[allow(unconditional_recursion, clippy::extra_unused_type_parameters)]
    fn assert_has_impls<'a, T>()
    where
        T: Encode + Decode<'a> + Packet,
    {
        assert_has_impls::<RegularStruct>();
        assert_has_impls::<UnitStruct>();
        assert_has_impls::<EmptyStruct>();
        assert_has_impls::<TupleStruct>();
        assert_has_impls::<StructWithGenerics>();
        assert_has_impls::<TupleStructWithGenerics>();
    }

    #[test]
    fn packet_name() {
        assert_eq!(RegularStruct::NAME, "RegularStruct");
        assert_eq!(UnitStruct::NAME, "UnitStruct");
        assert_eq!(StructWithGenerics::<()>::NAME, "StructWithGenerics");
    }

    #[cfg(feature = "encryption")]
    const CRYPT_KEY: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

    #[derive(PartialEq, Debug, Encode, Decode, Packet)]
    #[packet(id = 42, side = PacketSide::Clientbound)]
    struct TestPacket<'a> {
        a: bool,
        b: u8,
        c: i32,
        d: f32,
        e: f64,
        f: BlockPos,
        g: Hand,
        h: Ident<Cow<'a, str>>,
        i: ItemStack,
        j: Text,
        k: VarInt,
        l: VarLong,
        m: &'a str,
        n: &'a [u8; 10],
        o: [u128; 3],
    }

    impl<'a> TestPacket<'a> {
        fn new(string: &'a str) -> Self {
            Self {
                a: true,
                b: 12,
                c: -999,
                d: 5.001,
                e: 1e10,
                f: BlockPos::new(1, 2, 3),
                g: Hand::Off,
                h: Ident::new("minecraft:whatever").unwrap(),
                i: ItemStack::new(ItemKind::WoodenSword, 12),
                j: "my ".into_text() + "fancy".italic() + " text",
                k: VarInt(123),
                l: VarLong(456),
                m: string,
                n: &[7; 10],
                o: [123456789; 3],
            }
        }
    }

    fn check_test_packet(dec: &mut PacketDecoder, string: &str) {
        let frame = dec.try_next_packet().unwrap().unwrap();

        let pkt = frame.decode::<TestPacket>().unwrap();

        assert_eq!(&pkt, &TestPacket::new(string));
    }

    #[test]
    fn packets_round_trip() {
        let mut buf = BytesMut::new();

        let mut enc = PacketEncoder::new();

        enc.append_packet(&TestPacket::new("first")).unwrap();
        #[cfg(feature = "compression")]
        enc.set_compression(0.into());
        enc.append_packet(&TestPacket::new("second")).unwrap();
        buf.unsplit(enc.take().unwrap());
        #[cfg(feature = "encryption")]
        enc.enable_encryption(&CRYPT_KEY, &[1; 16]);
        enc.append_packet(&TestPacket::new("third")).unwrap();
        enc.prepend_packet(&TestPacket::new("fourth")).unwrap();

        buf.unsplit(enc.take().unwrap());

        let mut dec = PacketDecoder::new();

        dec.queue_bytes(buf);

        check_test_packet(&mut dec, "first");

        #[cfg(feature = "compression")]
        dec.set_compression(0.into());

        check_test_packet(&mut dec, "second");

        #[cfg(feature = "encryption")]
        dec.enable_encryption(&CRYPT_KEY, &[1; 16]);

        check_test_packet(&mut dec, "fourth");
        check_test_packet(&mut dec, "third");
    }
}
