use std::borrow::Cow;
use std::collections::BTreeSet;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use chunkedge_ident::Ident;
use chunkedge_protocol::encode::{PacketWriter, WritePacket};
use chunkedge_protocol::packets::play::UpdateTagsS2c;
pub use chunkedge_protocol::packets::play::update_tags_s2c::RegistryMap;
use chunkedge_server_common::Server;

use crate::RegistrySet;

/// Groups registry entries by tag. Tags can change after startup because
/// they refer to existing registry IDs.
///
/// Edit [`Self::registries`] during [`Update`] to send the new tags to all
/// connected clients in [`PostUpdate`].
#[derive(Debug, Resource, Default)]
pub struct TagsRegistry {
    pub registries: RegistryMap,
    known_groups: BTreeSet<Ident<String>>,
    cached_packet: Vec<u8>,
}

pub(super) fn build(app: &mut App) {
    app.init_resource::<TagsRegistry>()
        .add_systems(PreStartup, init_tags_registry)
        .add_systems(PostStartup, cache_tags_packet.in_set(RegistrySet))
        .add_systems(PostUpdate, cache_tags_packet.in_set(RegistrySet));
}

impl TagsRegistry {
    /// Returns bytes of the cached [`UpdateTagsS2c`] packet.
    pub fn sync_tags_packet(&self) -> &[u8] {
        &self.cached_packet
    }

    pub fn default_tags() -> chunkedge_protocol::packets::configuration::UpdateTagsS2c<'static> {
        let registries =
            serde_json::from_str::<RegistryMap>(include_str!("../extracted/tags.json"))
                .expect("tags.json must have expected structure");

        chunkedge_protocol::packets::configuration::UpdateTagsS2c {
            groups: Cow::Owned(registries),
        }
    }
}

fn init_tags_registry(mut tags: ResMut<TagsRegistry>) {
    tags.registries = TagsRegistry::default_tags().groups.into_owned();
}

fn cache_tags_packet(server: Res<Server>, tags: ResMut<TagsRegistry>) {
    if !tags.is_changed() {
        return;
    }

    let tags = tags.into_inner();
    tags.known_groups.extend(tags.registries.keys().cloned());

    // Clients keep tags for groups omitted from the packet. Send an empty
    // group to clear its tags, even if a client is still joining.
    let mut groups = Cow::Borrowed(&tags.registries);
    for id in &tags.known_groups {
        if !tags.registries.contains_key(id) {
            groups.to_mut().insert(id.clone(), Default::default());
        }
    }

    tags.cached_packet.clear();
    let mut writer = PacketWriter::new(&mut tags.cached_packet, server.compression_threshold());
    writer.write_packet(&UpdateTagsS2c { groups });
}
