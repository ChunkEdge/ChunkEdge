use chunkedge_binary::{Bounded, Decode, Encode};
pub use chunkedge_generated::game_rule::GameRule;

use crate::Packet;

/// Sets game rule values from the client (edit-game-rules screens).
#[derive(Clone, Debug, Encode, Decode, Packet)]
pub struct SetGameRuleC2s {
    pub entries: Bounded<Vec<SetGameRuleEntry>, 256>,
}

#[derive(Clone, Debug, Encode, Decode)]
pub struct SetGameRuleEntry {
    pub game_rule: GameRule,
    pub value: Bounded<String, 64>,
}
