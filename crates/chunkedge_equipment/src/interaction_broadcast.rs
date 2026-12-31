use chunkedge_inventory::{HeldItem, Inventory, PlayerAction};
use chunkedge_server::ItemKind;
use chunkedge_server::entity::living::LivingEntityFlags;
use chunkedge_server::event_loop::PacketMessage;
use chunkedge_server::interact_item::InteractItemMessage;
use chunkedge_server::protocol::packets::play::PlayerActionC2s;

use super::*;

/// This component will broadcast item interactions (e.g. drawing a bow, eating
/// food) to other players using `LivingEntityFlags::set_using_item`.
#[derive(Debug, Default, Clone, Component)]
pub struct EquipmentInteractionBroadcast;

// Sets flag to true when the client starts interacting with an
// item.
pub(crate) fn start_interaction(
    mut clients: Query<
        (&Inventory, &HeldItem, &mut LivingEntityFlags),
        (With<Client>, With<EquipmentInteractionBroadcast>),
    >,
    mut messages: MessageReader<InteractItemMessage>,
) {
    for message in messages.read() {
        if let Ok((inv, held_item, mut flags)) = clients.get_mut(message.client) {
            let item = inv.slot(held_item.slot()).item;
            let has_arrows = inv.first_slot_with_item(ItemKind::Arrow, i8::MAX).is_some();
            if (item == ItemKind::Bow && !has_arrows)
                || (item == ItemKind::Crossbow
                    && !has_arrows
                    && inv.slot(45).item != ItemKind::FireworkRocket)
            {
                continue;
            }
            flags.set_using_item(true);
        }
    }
}

// Sets flag to false when the client stops interacting with an
// item.
pub(crate) fn stop_interaction(
    mut clients: Query<&mut LivingEntityFlags, (With<Client>, With<EquipmentInteractionBroadcast>)>,
    mut packets: MessageReader<PacketMessage>,
) {
    for packet in packets.read() {
        if let Some(pkt) = packet.decode::<PlayerActionC2s>()
            && matches!(
                pkt.action,
                PlayerAction::ReleaseUseItem | PlayerAction::CancelUseItem
            )
            && let Ok(mut flags) = clients.get_mut(packet.client)
        {
            flags.set_using_item(false);
        }
    }
}
