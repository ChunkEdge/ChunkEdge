use chunkedge_binary::{Bounded, Decode, Encode};

use super::select_known_packs_s2c::KnownPack;
use crate::{Packet, PacketState};

#[derive(Clone, Debug, Encode, Decode, Packet)]
#[packet(state = PacketState::Configuration)]
pub struct SelectKnownPacksC2s<'a> {
    pub packs: Bounded<Vec<KnownPack<'a>>, 64>,
}
