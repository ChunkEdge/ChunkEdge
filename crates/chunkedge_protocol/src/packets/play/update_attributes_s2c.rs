use std::borrow::Cow;

use chunkedge_binary::{Bounded, Decode, Encode, VarInt};
use chunkedge_ident::Ident;

use crate::Packet;
#[derive(Clone, Debug, Encode, Decode, Packet)]
pub struct UpdateAttributesS2c<'a> {
    pub entity_id: VarInt,
    pub properties: Bounded<Vec<AttributeProperty<'a>>, 128>,
}

#[derive(Clone, PartialEq, Debug, Encode, Decode)]
pub struct AttributeProperty<'a> {
    pub id: VarInt, /* This could be an enum, but seems like arbitrary values are supported,
                     * while a few are special */
    pub value: f64,
    pub modifiers: Vec<AttributeModifier<'a>>,
}

#[derive(Clone, PartialEq, Debug, Encode, Decode)]
pub struct AttributeModifier<'a> {
    pub id: Ident<Cow<'a, str>>,
    pub amount: f64,
    pub operation: u8,
}
