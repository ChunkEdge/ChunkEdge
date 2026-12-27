use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use chunkedge_ident::Ident;
use chunkedge_protocol::VarInt;
use chunkedge_protocol::encode::{PacketTooLarge, PacketWriter, WritePacket};
use chunkedge_protocol::packets::play::UpdateTagsS2c;
pub use chunkedge_protocol::packets::play::update_tags_s2c::RegistryMap;
use chunkedge_server_common::Server;
use serde::Deserialize;

use crate::codec::RegistryValue;
use crate::{RegistryCodec, RegistrySet};

type TagGroup<T> = BTreeMap<Ident<String>, Vec<T>>;

#[derive(Deserialize)]
#[serde(untagged)]
enum ExtractedGroup {
    Static(TagGroup<VarInt>),
    Dynamic(TagGroup<Ident<String>>),
}

fn resolve(entries: &[RegistryValue], tags: &TagGroup<Ident<String>>) -> TagGroup<VarInt> {
    let ids: BTreeMap<_, _> = entries
        .iter()
        .enumerate()
        .map(|(i, entry)| (&entry.name, VarInt(i as i32)))
        .collect();
    tags.iter()
        .map(|(tag, names)| {
            // Entries removed during startup no longer belong to any tag.
            (
                tag.clone(),
                names
                    .iter()
                    .filter_map(|name| ids.get(name).copied())
                    .collect(),
            )
        })
        .collect()
}

/// Groups registry entries by tag. Tags can change after startup because
/// they refer to existing registry IDs.
///
/// Edit [`Self::registries`] during [`Update`] to send the new tags to all
/// connected clients in [`PostUpdate`].
/// Tags added or replaced in [`Startup`] must use the final registry IDs.
#[derive(Debug, Resource, Default)]
pub struct TagsRegistry {
    pub registries: RegistryMap,
    startup_defaults: BTreeMap<Ident<String>, (TagGroup<VarInt>, TagGroup<Ident<String>>)>,
    known_groups: BTreeSet<Ident<String>>,
    cached_packet: Vec<u8>,
    oversized: Option<PacketTooLarge>,
}

pub(super) fn build(app: &mut App) {
    app.init_resource::<TagsRegistry>()
        .add_systems(
            PreStartup,
            (|mut tags: ResMut<TagsRegistry>, codec: Res<RegistryCodec>| {
                *tags = TagsRegistry::from_codec(&codec);
            })
            .after(crate::biome::load_default_biomes),
        )
        .add_systems(
            PostStartup,
            (resolve_default_tags, cache_tags_packet)
                .chain()
                .in_set(RegistrySet),
        )
        .add_systems(PostUpdate, cache_tags_packet.in_set(RegistrySet));
}

impl TagsRegistry {
    /// Returns bytes of the cached [`UpdateTagsS2c`] packet.
    pub fn sync_tags_packet(&self) -> &[u8] {
        &self.cached_packet
    }

    pub fn write_sync_tags<W: WritePacket>(&self, writer: &mut W) {
        if let Some(err) = self.oversized {
            writer.on_packet_too_large(err);
        } else {
            writer.write_packet_bytes(self.sync_tags_packet());
        }
    }

    fn from_codec(codec: &RegistryCodec) -> Self {
        let extracted: BTreeMap<Ident<String>, ExtractedGroup> =
            serde_json::from_str(include_str!("../extracted/tags.json"))
                .expect("tags.json must have expected structure");
        let mut tags = Self::default();
        for (registry, group) in extracted {
            let entries = match group {
                ExtractedGroup::Static(entries) => entries,
                ExtractedGroup::Dynamic(names) => {
                    let Some(entries) = codec.registries().get(&registry) else {
                        continue;
                    };
                    let ids = resolve(entries, &names);
                    tags.startup_defaults
                        .insert(registry.clone(), (ids.clone(), names));
                    ids
                }
            };
            tags.registries.insert(registry, entries);
        }
        tags
    }

    /// Returns tags for the unmodified default codec. Use the app's [`TagsRegistry`]
    /// for the IDs assigned to clients after startup.
    pub fn default_tags() -> chunkedge_protocol::packets::configuration::UpdateTagsS2c<'static> {
        chunkedge_protocol::packets::configuration::UpdateTagsS2c {
            groups: Cow::Owned(Self::from_codec(&RegistryCodec::default()).registries),
        }
    }
}

fn resolve_default_tags(mut tags: ResMut<TagsRegistry>, codec: Res<RegistryCodec>) {
    for (registry, (original, names)) in std::mem::take(&mut tags.startup_defaults) {
        let Some(entries) = codec.registries().get(&registry) else {
            tags.registries.remove(&registry);
            continue;
        };
        let Some(group) = tags.registries.get_mut(&registry) else {
            continue;
        };
        // Keep explicit startup overrides and deletions.
        for (tag, ids) in resolve(entries, &names) {
            if let Some(current) = group.get_mut(&tag)
                && *current == original[&tag]
            {
                *current = ids;
            }
        }
    }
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
    tags.oversized = writer.oversized;
}
