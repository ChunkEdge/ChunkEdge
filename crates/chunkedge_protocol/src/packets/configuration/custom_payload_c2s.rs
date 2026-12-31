use crate::custom_payload::ServerboundPayload;
use crate::{Packet, PacketState};
use chunkedge_binary::{Decode, Encode};

#[derive(Clone, Debug, Encode, Decode, Packet)]
#[packet(state = PacketState::Configuration)]
/// A custom payload sent from the client to the server.
/// You can read more about custom payloads [here](https://wiki.vg/Plugin_channels).
pub struct CustomPayloadC2s<'a>(pub ServerboundPayload<'a>);
