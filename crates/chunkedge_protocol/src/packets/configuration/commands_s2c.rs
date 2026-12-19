use crate::packets::play::commands_s2c::Node;
use crate::{Packet, PacketState};
use chunkedge_binary::{Decode, Encode, VarInt};

#[derive(Clone, Debug, Encode, Decode, Packet)]
#[packet(state = PacketState::Configuration)]
pub struct CommandsS2c<'a> {
    pub commands: Vec<Node<'a>>,
    pub root_index: VarInt,
}
