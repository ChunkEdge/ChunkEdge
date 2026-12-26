use chunkedge_binary::{Bounded, Decode, Encode};

use crate::{Packet, PacketState};

#[derive(Copy, Clone, Debug, Encode, Decode, Packet)]
#[packet(state = PacketState::Login)]
/// Sent by the server to the client to initiate the login process.
pub struct KeyS2c<'a> {
    pub salt: i64,
    pub server_id: Bounded<&'a str, 20>,
    pub public_key: Bounded<&'a [u8], 384>,
    pub should_authenticate: bool,
}
