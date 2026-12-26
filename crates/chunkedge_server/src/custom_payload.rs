use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use chunkedge_binary::Bounded;
use chunkedge_protocol::packets::play::{CustomPayloadC2s, CustomPayloadS2c};
use chunkedge_protocol::{Ident, WritePacket};

use crate::client::Client;
use crate::event_loop::{EventLoopPreUpdate, PacketMessage};

pub struct CustomPayloadPlugin;

impl Plugin for CustomPayloadPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<CustomPayloadMessage>()
            .add_systems(EventLoopPreUpdate, handle_custom_payload);
    }
}

#[derive(Message, Clone, Debug)]
pub struct CustomPayloadMessage {
    pub client: Entity,
    pub channel: Ident<String>,
    pub data: Box<[u8]>,
}

impl Client {
    pub fn send_custom_payload(&mut self, channel: Ident<&str>, data: &[u8]) {
        self.write_packet(&CustomPayloadS2c {
            channel: channel.into(),
            data: Bounded(data.into()),
        });
    }
}

fn handle_custom_payload(
    mut packets: MessageReader<PacketMessage>,
    mut messages: MessageWriter<CustomPayloadMessage>,
) {
    for packet in packets.read() {
        if let Some(pkt) = packet.decode::<CustomPayloadC2s>() {
            messages.write(CustomPayloadMessage {
                client: packet.client,
                channel: pkt.0.channel.into(),
                data: pkt.0.data.0.into(),
            });
        }
    }
}
