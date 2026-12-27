use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use chunkedge_ident::Ident;
use chunkedge_protocol::VarInt;
use chunkedge_protocol::encode::{PacketBatch, PacketBytes, PacketWriter, WritePacket};
use chunkedge_protocol::packets::play::UpdateTagsS2c;
pub use chunkedge_protocol::packets::play::update_tags_s2c::RegistryMap;
use chunkedge_server_common::Server;
use serde::Deserialize;

use crate::{RegistryCodec, RegistrySet};

static STATIC_REGISTRIES: LazyLock<BTreeSet<&str>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../extracted/static_registries.json"))
        .expect("static_registries.json must contain static registry names")
});

type TagGroup<T> = BTreeMap<Ident<String>, Vec<T>>;

#[derive(Deserialize)]
#[serde(untagged)]
enum ExtractedGroup {
    Static(TagGroup<VarInt>),
    Dynamic(TagGroup<Ident<String>>),
}

/// Tags available in [`crate::RegistrySetup`]. Dynamic registry IDs can change until
/// registration finishes, so their members are identified by name.
#[derive(Resource, Debug)]
pub struct StartupTags {
    pub dynamic: BTreeMap<Ident<String>, TagGroup<Ident<String>>>,
    pub static_groups: RegistryMap,
}

impl Default for StartupTags {
    fn default() -> Self {
        let extracted: BTreeMap<Ident<String>, ExtractedGroup> =
            serde_json::from_str(include_str!("../extracted/tags.json"))
                .expect("tags.json must have expected structure");
        let mut dynamic = BTreeMap::new();
        let mut static_groups = RegistryMap::new();
        for (registry, group) in extracted {
            match group {
                ExtractedGroup::Static(entries) => {
                    static_groups.insert(registry, entries);
                }
                ExtractedGroup::Dynamic(names) => {
                    dynamic.insert(registry, names);
                }
            }
        }
        Self {
            dynamic,
            static_groups,
        }
    }
}

impl StartupTags {
    fn resolve(self, codec: &RegistryCodec) -> RegistryMap {
        let mut groups = self.static_groups;
        for (registry, tags) in self.dynamic {
            if !codec.registries().contains_key(&registry) {
                continue;
            }
            let entries = tags
                .into_iter()
                .map(|(tag, names)| {
                    // Removed entries no longer belong to any tag.
                    let ids = names
                        .iter()
                        .filter_map(|name| {
                            codec.entry_id(registry.as_str(), name.as_str()).map(VarInt)
                        })
                        .collect();
                    (tag, ids)
                })
                .collect();
            groups.insert(registry, entries);
        }
        groups
    }
}

/// Groups registry entries by tag. Tags can change after startup because
/// they refer to existing registry IDs.
///
/// Edit [`Self::registries`] during [`Update`] to send the new tags to all
/// connected clients in [`PostUpdate`].
/// Use [`StartupTags`] while registering entries.
#[derive(Debug, Resource, Default)]
pub struct TagsRegistry {
    pub registries: RegistryMap,
    known_groups: BTreeSet<Ident<String>>,
    cached_packet: PacketBatch,
}

pub(super) fn build(app: &mut App) {
    app.init_resource::<StartupTags>()
        .add_systems(
            PreStartup,
            resolve_default_tags
                .after(crate::codec::freeze_registry_codec)
                .in_set(RegistrySet),
        )
        .add_systems(PostStartup, cache_tags_packet.in_set(RegistrySet))
        .add_systems(PostUpdate, cache_tags_packet.in_set(RegistrySet));
}

impl TagsRegistry {
    /// Returns bytes of the cached [`UpdateTagsS2c`] packet.
    pub fn sync_tags_packet(&self) -> PacketBytes<'_> {
        self.cached_packet.as_bytes()
    }

    pub fn write_sync_tags<W: WritePacket>(&self, writer: &mut W) {
        writer.write_packet_batch(self.sync_tags_packet());
    }

    /// Returns tags for the unmodified default codec. Use the app's [`TagsRegistry`]
    /// for the IDs assigned to clients after startup.
    pub fn default_tags() -> chunkedge_protocol::packets::configuration::UpdateTagsS2c<'static> {
        chunkedge_protocol::packets::configuration::UpdateTagsS2c {
            groups: Cow::Owned(StartupTags::default().resolve(&RegistryCodec::default())),
        }
    }
}

fn resolve_default_tags(world: &mut World) {
    let startup = world.remove_resource::<StartupTags>().unwrap();
    world.insert_resource(TagsRegistry {
        registries: startup.resolve(world.resource::<RegistryCodec>()),
        ..Default::default()
    });
}

fn cache_tags_packet(server: Res<Server>, codec: Res<RegistryCodec>, tags: ResMut<TagsRegistry>) {
    if !tags.is_changed() {
        return;
    }

    let tags = tags.into_inner();
    // Vanilla looks up every registry, even for empty groups. Filter before
    // either packet cache or the set of previously sent groups sees the key.
    tags.registries.retain(|key, _| {
        let valid =
            STATIC_REGISTRIES.contains(key.as_str()) || codec.registries().contains_key(key);
        if !valid {
            tracing::warn!("Ignoring tags for unknown registry {key}");
        }
        valid
    });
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
