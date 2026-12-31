use std::borrow::Cow;
use std::hash::Hash;
use std::io::Write;

use anyhow::Context;
use chunkedge_generated::attributes::{EntityAttribute, EntityAttributeOperation};
use chunkedge_generated::block::{BlockEntityKind, BlockKind, BlockState};
use chunkedge_generated::game_rule::GameRule;
use chunkedge_generated::item::ItemKind;
use chunkedge_generated::registry_id::RegistryId;
use chunkedge_ident::{Ident, IdentError};
use chunkedge_nbt::compound::NetworkCompound;
use chunkedge_nbt::{Compound, Value};
use chunkedge_text::color::RgbColor;
use indexmap::IndexMap;
use uuid::Uuid;

use crate::{Bounded, Decode, Encode, VarInt};

impl<T: Encode> Encode for Option<T> {
    fn encode(&self, mut w: impl Write) -> anyhow::Result<()> {
        match self {
            Some(t) => {
                true.encode(&mut w)?;
                t.encode(w)
            }
            None => false.encode(w),
        }
    }
}

impl<'a, T: Decode<'a>> Decode<'a> for Option<T> {
    fn decode(r: &mut &'a [u8]) -> anyhow::Result<Self> {
        Ok(if bool::decode(r)? {
            Some(T::decode(r)?)
        } else {
            None
        })
    }
}

impl Encode for Uuid {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        self.as_u128().encode(w)
    }
}

impl<'a> Decode<'a> for Uuid {
    fn decode(r: &mut &'a [u8]) -> anyhow::Result<Self> {
        u128::decode(r).map(Uuid::from_u128)
    }
}

impl Encode for Compound {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        Ok(chunkedge_nbt::to_binary(self, w, None::<&'static str>)?)
    }
}

impl Decode<'_> for Compound {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        // Check for null compound.
        if r.first() == Some(&0) {
            *r = &r[1..];
            return Ok(Compound::new());
        }

        // TODO: consider if we need to bound the input slice or add some other
        // mitigation to prevent excessive memory usage on hostile input.
        Ok(chunkedge_nbt::from_unnamed_binary(r)?)
    }
}

/// Any NBT tag, written as its tag byte followed by the payload (vanilla's
/// `ByteBufCodecs.TAG`).
impl Encode for Value {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        Ok(chunkedge_nbt::to_unnamed_value_binary(self, w)?)
    }
}

impl Decode<'_> for Value {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        Ok(chunkedge_nbt::from_unnamed_value(r)?)
    }
}

impl Encode for NetworkCompound {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        Ok(chunkedge_nbt::to_network_binary(&self.compound, w)?)
    }
}

impl Decode<'_> for NetworkCompound {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        Ok(NetworkCompound {
            compound: chunkedge_nbt::from_network_binary(r)?,
        })
    }
}

impl<S: Encode> Encode for Ident<S> {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        self.as_ref().encode(w)
    }
}

impl<'a, S> Decode<'a> for Ident<S>
where
    S: Decode<'a>,
    Ident<S>: TryFrom<S, Error = IdentError>,
{
    fn decode(r: &mut &'a [u8]) -> anyhow::Result<Self> {
        Ok(Ident::try_from(S::decode(r)?)?)
    }
}

impl<const MAX: usize> Encode for Bounded<Ident<Cow<'_, str>>, MAX> {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        Bounded::<_, MAX>(self.0.as_str()).encode(w)
    }
}

impl<'a, const MAX: usize> Decode<'a> for Bounded<Ident<Cow<'a, str>>, MAX> {
    fn decode(r: &mut &'a [u8]) -> anyhow::Result<Self> {
        let raw = Bounded::<&str, MAX>::decode(r)?;
        Ok(Bounded(Ident::new(raw.0)?))
    }
}

impl Encode for GameRule {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        VarInt(self.to_raw()).encode(w)
    }
}

impl Decode<'_> for GameRule {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        Self::from_raw(VarInt::decode(r)?.0).context("invalid game rule ID")
    }
}

impl Encode for BlockState {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        VarInt(i32::from(self.to_raw())).encode(w)
    }
}

impl Decode<'_> for BlockState {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        let id = VarInt::decode(r)?.0;
        let errmsg = "invalid block state ID";

        BlockState::from_raw(id.try_into().context(errmsg)?).context(errmsg)
    }
}

impl Encode for BlockKind {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        VarInt(i32::from(self.to_raw())).encode(w)
    }
}

impl Decode<'_> for BlockKind {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        let id = VarInt::decode(r)?.0;
        let errmsg = "invalid block kind ID";

        BlockKind::from_raw(id.try_into().context(errmsg)?).context(errmsg)
    }
}

impl Encode for BlockEntityKind {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        VarInt(self.id() as i32).encode(w)
    }
}

impl<'a> Decode<'a> for BlockEntityKind {
    fn decode(r: &mut &'a [u8]) -> anyhow::Result<Self> {
        let id = VarInt::decode(r)?;
        Self::from_id(id.0 as u32).with_context(|| format!("id {}", id.0))
    }
}

impl Encode for ItemKind {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        VarInt(i32::from(self.to_raw())).encode(w)
    }
}

impl Decode<'_> for ItemKind {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        let id = VarInt::decode(r)?.0;
        let errmsg = "invalid item ID";

        ItemKind::from_raw(id.try_into().context(errmsg)?).context(errmsg)
    }
}

impl Encode for RegistryId {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        VarInt(self.id()).encode(w)
    }
}

impl<'a> Decode<'a> for RegistryId {
    fn decode(r: &mut &'a [u8]) -> anyhow::Result<Self> {
        let id = VarInt::decode(r)?;
        Ok(RegistryId::new(id.0))
    }
}

impl Encode for EntityAttributeOperation {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        VarInt(*self as i32).encode(w)
    }
}

impl Decode<'_> for EntityAttributeOperation {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        match VarInt::decode(r)?.0 {
            0 => Ok(EntityAttributeOperation::Add),
            1 => Ok(EntityAttributeOperation::MultiplyTotal),
            2 => Ok(EntityAttributeOperation::MultiplyBase),
            _ => Err(anyhow::anyhow!("invalid entity attribute operation")),
        }
    }
}

impl Encode for EntityAttribute {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        VarInt(i32::from(self.get_id())).encode(w)?;
        Ok(())
    }
}

impl<'a> Decode<'a> for EntityAttribute {
    fn decode(r: &mut &'a [u8]) -> anyhow::Result<Self> {
        let id = VarInt::decode(r)?.0;
        EntityAttribute::from_id(id as u8).context("invalid entity attribute ID")
    }
}

impl Encode for RgbColor {
    fn encode(&self, w: impl Write) -> anyhow::Result<()> {
        self.into_bits().encode(w)
    }
}

impl Decode<'_> for RgbColor {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        let color = u32::decode(r)?;
        Ok(Self::from_bits(color))
    }
}

impl<K: Encode, V: Encode> Encode for IndexMap<K, V> {
    fn encode(&self, mut w: impl Write) -> anyhow::Result<()> {
        VarInt(self.len() as i32).encode(&mut w)?;
        for (key, value) in self {
            key.encode(&mut w)?;
            value.encode(&mut w)?;
        }
        Ok(())
    }
}

impl<'a, K: Decode<'a> + Hash + Eq, V: Decode<'a>> Decode<'a> for IndexMap<K, V> {
    fn decode(r: &mut &'a [u8]) -> anyhow::Result<Self> {
        let len = VarInt::decode(r)?.0 as usize;
        let mut map = IndexMap::with_capacity(len);
        for _ in 0..len {
            let key = K::decode(r)?;
            let value = V::decode(r)?;
            map.insert(key, value);
        }
        Ok(map)
    }
}
