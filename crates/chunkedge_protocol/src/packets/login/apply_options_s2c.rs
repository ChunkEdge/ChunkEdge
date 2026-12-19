use chunkedge_binary::{Decode, Encode};

use crate::{Packet, PacketState};

#[derive(Clone, Debug, Encode, Decode, Packet)]
#[packet(state = PacketState::Login)]
pub struct ApplyOptionsS2c {
    pub options: ConnectionOptions,
}

/// Stream settings that take effect immediately after the client's acknowledgement.
#[bitfield_struct::bitfield(u8)]
#[derive(PartialEq, Eq, Encode, Decode)]
pub struct ConnectionOptions {
    pub encryption: bool,
    pub compression: bool,
    #[bits(6)]
    _padding: u8,
}
