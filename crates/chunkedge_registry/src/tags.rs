use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use chunkedge_ident::Ident;
use chunkedge_protocol::VarInt;
use chunkedge_protocol::encode::{PacketBatch, PacketBytes, PacketWriter, WritePacket};
pub use chunkedge_protocol::packets::play::update_tags_s2c::RegistryMap;
use chunkedge_protocol::packets::{configuration, play::UpdateTagsS2c};
use chunkedge_server_common::Server;
use serde::Deserialize;

use crate::{RegistryCodec, RegistrySet};

static STATIC_REGISTRIES: LazyLock<BTreeSet<&str>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../extracted/static_registries.json"))
        .expect("static_registries.json must contain static registry names")
});

type TagGroup<T> = BTreeMap<Ident<String>, Vec<T>>;

/// Tags available in [`crate::RegistrySetup`]. Dynamic registry IDs can change until
/// registration finishes, so their members are identified by name.
/// Removing a default tag clears its members while keeping its name bound
/// for registry entries that reference it.
#[derive(Resource, Clone, Debug, Deserialize)]
pub struct StartupTags {
    pub dynamic: BTreeMap<Ident<String>, TagGroup<Ident<String>>>,
    pub static_groups: RegistryMap,
}

static DEFAULT_TAGS: LazyLock<StartupTags> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../extracted/tags.json"))
        .expect("tags.json must have expected structure")
});

impl Default for StartupTags {
    fn default() -> Self {
        DEFAULT_TAGS.clone()
    }
}

fn restore_definitions<T>(
    groups: &mut BTreeMap<Ident<String>, TagGroup<T>>,
    defaults: &BTreeMap<Ident<String>, TagGroup<T>>,
) {
    for (registry, tags) in defaults {
        let group = groups.entry(registry.clone()).or_default();
        for name in tags.keys() {
            if !group.contains_key(name) {
                group.insert(name.clone(), Vec::new());
            }
        }
    }
}

impl StartupTags {
    pub(super) fn resolve(mut self, codec: &RegistryCodec) -> TagsRegistry {
        restore_definitions(&mut self.dynamic, &DEFAULT_TAGS.dynamic);
        restore_definitions(&mut self.static_groups, &DEFAULT_TAGS.static_groups);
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
        let definitions = groups
            .iter()
            .filter(|(key, _)| {
                STATIC_REGISTRIES.contains(key.as_str()) || codec.registries().contains_key(*key)
            })
            .map(|(key, group)| (key.clone(), group.keys().cloned().collect()))
            .collect();
        TagsRegistry {
            registries: groups,
            definitions,
            play: PacketBatch::default(),
            configuration: PacketBatch::default(),
        }
    }
}

/// Groups registry entries by tag. Tags can change after startup because
/// they refer to existing registry IDs.
///
/// Edit [`Self::registries`] during [`Update`] to send the new tags to all
/// connected clients in [`PostUpdate`].
/// Use [`StartupTags`] while registering entries.
/// Removing a startup tag clears its members. Its name must remain bound
/// because a registry definition may refer to it. Runtime additions can be removed.
#[derive(Debug, Resource)]
pub struct TagsRegistry {
    pub registries: RegistryMap,
    definitions: BTreeMap<Ident<String>, Vec<Ident<String>>>,
    play: PacketBatch,
    configuration: PacketBatch,
}

pub(super) fn build(app: &mut App) {
    app.init_resource::<StartupTags>()
        .add_systems(PostStartup, cache_tags_packet.in_set(RegistrySet))
        .add_systems(PostUpdate, cache_tags_packet.in_set(RegistrySet));
}

impl TagsRegistry {
    /// Returns bytes of the cached [`UpdateTagsS2c`] packet.
    pub fn sync_tags_packet(&self) -> PacketBytes<'_> {
        self.play.as_bytes()
    }

    /// The same snapshot framed for clients in configuration.
    pub fn configuration_packet(&self) -> PacketBytes<'_> {
        self.configuration.as_bytes()
    }

    pub fn write_sync_tags<W: WritePacket>(&self, writer: &mut W) {
        writer.write_packet_batch(self.sync_tags_packet());
    }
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
    // Clients retain omitted groups. Remember runtime groups too, but only
    // startup definitions can be referenced by the finalized registries.
    for id in tags.registries.keys() {
        if !tags.definitions.contains_key(id) {
            tags.definitions.insert(id.clone(), Vec::new());
        }
    }
    for (id, names) in &tags.definitions {
        let group = tags.registries.entry(id.clone()).or_default();
        for name in names {
            if !group.contains_key(name) {
                group.insert(name.clone(), Vec::new());
            }
        }
    }

    let threshold = server.compression_threshold();
    let groups = &tags.registries;
    tags.play.clear();
    tags.configuration.clear();
    PacketWriter::new(&mut tags.play, threshold).write_packet(&UpdateTagsS2c {
        groups: Cow::Borrowed(groups),
    });
    PacketWriter::new(&mut tags.configuration, threshold).write_packet(
        &configuration::UpdateTagsS2c {
            groups: Cow::Borrowed(groups),
        },
    );
}
