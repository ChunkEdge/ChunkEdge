use chunkedge_binary::{Decode, Encode, VarInt};

use crate::{BlockPos, Direction, Packet};

#[derive(Copy, Clone, Debug, Encode, Decode, Packet)]
pub struct PlayerActionC2s {
    pub action: PlayerAction,
    pub position: BlockPos,
    pub direction: Direction,
    pub sequence: VarInt,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Encode, Decode)]
pub enum PlayerAction {
    StartDestroyBlock,
    ChangeDestroyDirection,
    AbortDestroyBlock,
    StopDestroyBlock,
    DropAllItems,
    DropItem,
    ReleaseUseItem,
    /// Stops using the item without triggering its release action, such as firing a bow.
    CancelUseItem,
    SwapItemWithOffhand,
    Stab,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_action_wire_ids() {
        for (id, action) in [
            (6, PlayerAction::ReleaseUseItem),
            (7, PlayerAction::CancelUseItem),
            (8, PlayerAction::SwapItemWithOffhand),
            (9, PlayerAction::Stab),
        ] {
            assert_eq!(PlayerAction::decode(&mut &[id][..]).unwrap(), action);
            let mut bytes = vec![];
            action.encode(&mut bytes).unwrap();
            assert_eq!(bytes, [id]);
        }
    }
}
