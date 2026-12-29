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

fn known_registry(codec: &RegistryCodec, key: &Ident<String>) -> bool {
    STATIC_REGISTRIES.contains(key.as_str()) || codec.registries().contains_key(key)
}

impl StartupTags {
    pub(super) fn resolve(self, codec: &RegistryCodec) -> TagsRegistry {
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

        // A registry can refer to any default or startup tag, even if its members
        // were cleared during setup. Runtime additions have no such references.
        let mut required_tags: BTreeMap<_, BTreeSet<_>> = DEFAULT_TAGS
            .dynamic
            .iter()
            .filter(|(key, _)| codec.registries().contains_key(*key))
            .map(|(key, tags)| (key.clone(), tags.keys().cloned().collect()))
            .collect();
        for (key, tags) in DEFAULT_TAGS.static_groups.iter().chain(&groups) {
            if known_registry(codec, key) {
                required_tags
                    .entry(key.clone())
                    .or_default()
                    .extend(tags.keys().cloned());
            }
        }

        TagsRegistry {
            registries: groups,
            required_tags,
            sent_groups: BTreeSet::new(),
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
    required_tags: BTreeMap<Ident<String>, BTreeSet<Ident<String>>>,
    sent_groups: BTreeSet<Ident<String>>,
    play: PacketBatch,
    configuration: PacketBatch,
}

pub(super) fn build(app: &mut App) {
    app.init_resource::<StartupTags>()
        .add_systems(PostStartup, cache_tags_packet.in_set(RegistrySet))
        .add_systems(PostUpdate, cache_tags_packet.in_set(RegistrySet));
}

impl TagsRegistry {
    fn normalize(&mut self, codec: &RegistryCodec) {
        self.registries.retain(|key, _| {
            let valid = known_registry(codec, key);
            if !valid {
                tracing::warn!("Ignoring tags for unknown registry {key}");
            }
            valid
        });

        for (id, names) in &self.required_tags {
            let group = self.registries.entry(id.clone()).or_default();
            for name in names {
                if !group.contains_key(name) {
                    group.insert(name.clone(), Vec::new());
                }
            }
        }

        // Clients retain omitted groups. Send an empty group to clear its tags.
        for id in &self.sent_groups {
            self.registries.entry(id.clone()).or_default();
        }
    }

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
    tags.normalize(&codec);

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

    if tags.play.as_bytes().is_ok() {
        tags.sent_groups.extend(groups.keys().cloned());
    }
}
