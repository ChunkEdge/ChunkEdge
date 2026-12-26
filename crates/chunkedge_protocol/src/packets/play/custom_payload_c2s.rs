use crate::Packet;
use crate::custom_payload::ServerboundPayload;
use chunkedge_binary::{Decode, Encode};

#[derive(Clone, Debug, Encode, Decode, Packet)]
pub struct CustomPayloadC2s<'a>(pub ServerboundPayload<'a>);
