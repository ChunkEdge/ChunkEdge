use chunkedge_binary::{Bounded, Decode, Encode};

use crate::{Packet, PacketState};

#[derive(Clone, Debug, Encode, Decode, Packet)]
#[packet(state = PacketState::Login)]
/// Client session public key and integrity signature.
pub struct KeyC2s<'a> {
    pub public_key: Bounded<&'a [u8], 384>,
    pub signature: [u8; 32],
}
