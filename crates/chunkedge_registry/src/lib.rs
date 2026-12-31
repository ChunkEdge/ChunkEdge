#![doc = include_str!("../README.md")]

pub mod biome;
pub mod codec;
pub mod dimension_type;
pub mod tags;

use std::fmt::Debug;
use std::hash::Hash;
use std::marker::PhantomData;
use std::ops::{Index, IndexMut};

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
pub use biome::{BiomeRegistry, StartupBiomes};
use chunkedge_ident::Ident;
pub use codec::{RegistryCodec, StartupCodec};
pub use dimension_type::{DimensionTypeRegistry, StartupDimensionTypes};
use indexmap::IndexMap;
use indexmap::map::Entry;
pub use tags::{StartupTags, TagsRegistry};

pub struct RegistryPlugin;

/// Register biomes, dimensions, other codec entries and named tags in this
/// set during [`PreStartup`]. Defaults are loaded before the set runs. All
/// registry IDs are final by the time [`Startup`] systems can create layers.
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct RegistrySetup;

/// Finalizes the registry codec in [`PreStartup`] and refreshes the cached
/// tags packet in [`PostStartup`] and [`PostUpdate`].
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct RegistrySet;

impl Plugin for RegistryPlugin {
    fn build(&self, app: &mut App) {
        app.configure_sets(PreStartup, (RegistrySetup, RegistrySet).chain());

        app.init_resource::<StartupCodec>()
            .add_systems(PreStartup, load_defaults.before(RegistrySetup))
            .add_systems(PreStartup, finalize.in_set(RegistrySet));
        tags::build(app);
    }
}

fn load_defaults(world: &mut World) {
    let mut codec = world.resource_mut::<StartupCodec>();
    let biomes = biome::load(&mut codec);
    let dimensions = dimension_type::load(&mut codec);
    world.insert_resource(biomes);
    world.insert_resource(dimensions);
}

fn finalize(world: &mut World) {
    let mut codec = world.remove_resource::<StartupCodec>().unwrap();
    let biomes = BiomeRegistry::finalize(world.remove_resource().unwrap(), &mut codec);
    let dimensions = DimensionTypeRegistry::finalize(world.remove_resource().unwrap(), &mut codec);
    let codec = codec.finalize();
    let tags = world
        .remove_resource::<StartupTags>()
        .unwrap()
        .resolve(&codec);
    world.insert_resource(biomes);
    world.insert_resource(dimensions);
    world.insert_resource(codec);
    world.insert_resource(tags);
}

/// Entries that can be edited by name during [`RegistrySetup`]. Numeric IDs
/// become available through the finalized registry in [`Startup`].
#[derive(Resource, Clone, Debug)]
pub struct StartupRegistry<I, V> {
    items: IndexMap<Ident<String>, V>,
    _marker: PhantomData<I>,
}

impl<I, V> Default for StartupRegistry<I, V> {
    fn default() -> Self {
        Self {
            items: IndexMap::new(),
            _marker: PhantomData,
        }
    }
}

impl<I: RegistryIdx, V> StartupRegistry<I, V> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the inserted value, or `None` if the name is taken or the registry is full.
    pub fn insert<N: Into<Ident<String>>>(&mut self, name: N, item: V) -> Option<&mut V> {
        if self.items.len() >= I::MAX {
            return None;
        }
        match self.items.entry(name.into()) {
            Entry::Occupied(_) => None,
            Entry::Vacant(entry) => Some(entry.insert(item)),
        }
    }

    pub fn swap_to_front(&mut self, name: Ident<&str>) {
        if let Some(idx) = self.items.get_index_of(name.as_str()) {
            self.items.swap_indices(0, idx);
        }
    }

    pub fn remove(&mut self, name: Ident<&str>) -> Option<V> {
        self.items.shift_remove(name.as_str())
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn get(&self, name: Ident<&str>) -> Option<&V> {
        self.items.get(name.as_str())
    }

    pub fn get_mut(&mut self, name: Ident<&str>) -> Option<&mut V> {
        self.items.get_mut(name.as_str())
    }

    pub fn iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = (Ident<&str>, &V)> + ExactSizeIterator + '_ {
        self.items
            .iter()
            .map(|(name, value)| (name.as_str_ident(), value))
    }

    pub fn iter_mut(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = (Ident<&str>, &mut V)> + ExactSizeIterator + '_ {
        self.items
            .iter_mut()
            .map(|(name, value)| (name.as_str_ident(), value))
    }
}

impl<'a, I: RegistryIdx, V> Index<Ident<&'a str>> for StartupRegistry<I, V> {
    type Output = V;

    fn index(&self, index: Ident<&'a str>) -> &Self::Output {
        if let Some(item) = self.items.get(index.as_str()) {
            item
        } else {
            panic!("missing registry item with name '{index}'")
        }
    }
}

impl<'a, I: RegistryIdx, V> IndexMut<Ident<&'a str>> for StartupRegistry<I, V> {
    fn index_mut(&mut self, index: Ident<&'a str>) -> &mut Self::Output {
        if let Some(item) = self.items.get_mut(index.as_str()) {
            item
        } else {
            panic!("missing registry item with name '{index}'")
        }
    }
}

/// A finalized registry whose entry order determines the network IDs.
#[derive(Debug)]
pub struct Registry<I, V>(StartupRegistry<I, V>);

impl<I: RegistryIdx, V> Registry<I, V> {
    pub fn get(&self, name: Ident<&str>) -> Option<&V> {
        self.0.get(name)
    }

    pub fn index_of(&self, name: Ident<&str>) -> Option<I> {
        self.0.items.get_index_of(name.as_str()).map(I::from_index)
    }

    pub fn iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = (I, Ident<&str>, &V)> + ExactSizeIterator + '_ {
        self.0
            .iter()
            .enumerate()
            .map(|(i, (name, value))| (I::from_index(i), name, value))
    }
}

impl<'a, I: RegistryIdx, V> Index<Ident<&'a str>> for Registry<I, V> {
    type Output = V;

    fn index(&self, name: Ident<&'a str>) -> &Self::Output {
        &self.0[name]
    }
}

impl<I: RegistryIdx, V> Index<I> for Registry<I, V> {
    type Output = V;

    fn index(&self, index: I) -> &Self::Output {
        self.0
            .items
            .get_index(index.to_index())
            .unwrap_or_else(|| panic!("out of bounds registry index of {}", index.to_index()))
            .1
    }
}

pub trait RegistryIdx: Copy + Clone + PartialEq + Eq + PartialOrd + Ord + Hash + Debug {
    const MAX: usize;

    fn to_index(self) -> usize;
    fn from_index(idx: usize) -> Self;
}

#[cfg(test)]
mod tests {
    use chunkedge_ident::ident;
    use chunkedge_protocol::CompressionThreshold;
    use chunkedge_server_common::{ServerPlugin, ServerSettings};

    use super::*;
    use crate::biome::Biome;
    use crate::dimension_type::DimensionType;

    fn registry_app() -> App {
        let mut app = App::new();
        // The registry crate can run without the protocol's compression feature.
        app.insert_resource(ServerSettings {
            compression_threshold: CompressionThreshold(-1),
            ..Default::default()
        });
        app.add_plugins((ServerPlugin, RegistryPlugin));
        app
    }

    #[test]
    #[should_panic(expected = "references missing minecraft:world_clock entry minecraft:overworld")]
    fn retained_dimensions_require_their_clock() {
        let mut app = registry_app();
        app.world_mut()
            .resource_mut::<StartupCodec>()
            .registry_mut(ident!("world_clock"))
            .retain(|entry| entry.name.as_str() != "minecraft:overworld");
        app.update();
    }

    #[test]
    #[should_panic(
        expected = "minecraft:timeline entry minecraft:day at /clock references missing"
    )]
    fn retained_timeline_requires_its_clock_even_without_dimensions() {
        let mut codec = StartupCodec::default();
        codec.registry_mut(ident!("dimension_type")).clear();
        codec.registry_mut(ident!("world_clock")).clear();
        codec.finalize();
    }

    #[test]
    #[should_panic(expected = "references missing minecraft:damage_type entry minecraft:thorns")]
    fn nested_enchantment_references_are_checked() {
        let mut codec = StartupCodec::default();
        codec
            .registry_mut(ident!("damage_type"))
            .retain(|entry| entry.name.as_str() != "minecraft:thorns");
        codec.finalize();
    }

    #[test]
    fn replacing_references_allows_removing_the_old_clock() {
        let mut codec = StartupCodec::default();
        codec
            .registry_mut(ident!("world_clock"))
            .retain(|entry| entry.name.as_str() != "minecraft:overworld");
        codec.registry_mut(ident!("timeline")).clear();
        for entry in codec.registry_mut(ident!("dimension_type")) {
            let chunkedge_nbt::Value::Compound(dim) = &mut entry.element else {
                unreachable!()
            };
            dim.insert("default_clock", "the_end");
        }
        codec.finalize();
    }

    #[test]
    #[should_panic(expected = "registry minecraft:frog_variant must contain at least one entry")]
    fn empty_variant_registry_is_rejected() {
        let mut app = registry_app();
        app.add_systems(
            PreStartup,
            (|mut codec: ResMut<StartupCodec>| {
                codec.registry_mut(ident!("frog_variant")).clear();
            })
            .in_set(RegistrySetup),
        );
        app.update();
    }

    #[test]
    #[should_panic(
        expected = "registry minecraft:jukebox_song is missing required entry minecraft:11"
    )]
    fn default_music_disc_song_cannot_be_renamed() {
        let mut app = registry_app();
        let mut codec = app.world_mut().resource_mut::<StartupCodec>();
        let songs = codec.registry_mut(ident!("jukebox_song"));
        let song = songs
            .iter_mut()
            .find(|song| song.name.as_str() == "minecraft:11")
            .unwrap();
        song.name = ident!("test:song").into();
        app.update();
    }

    #[test]
    #[should_panic(
        expected = "registry minecraft:dispense_behavior is missing required entry minecraft:default"
    )]
    fn default_dispense_behavior_cannot_be_removed() {
        let mut app = registry_app();
        app.world_mut()
            .resource_mut::<StartupCodec>()
            .registry_mut(ident!("dispense_behavior"))
            .retain(|entry| entry.name.as_str() != "minecraft:default");
        app.update();
    }

    #[test]
    #[should_panic(expected = "vanilla does not synchronize registry minecraft:villager_type")]
    fn static_registry_cannot_be_replaced() {
        let mut app = registry_app();
        app.add_systems(
            PreStartup,
            (|mut codec: ResMut<StartupCodec>| {
                codec
                    .registries_mut()
                    .insert(ident!("villager_type").into(), vec![]);
            })
            .in_set(RegistrySetup),
        );
        app.update();
    }

    #[test]
    #[should_panic(expected = "biome registry must contain minecraft:plains")]
    fn missing_plains_is_rejected_before_startup() {
        let mut app = registry_app();
        app.add_systems(
            PreStartup,
            (|mut biomes: ResMut<StartupBiomes>| {
                biomes.remove(ident!("plains")).unwrap();
            })
            .in_set(RegistrySetup),
        );
        app.update();
    }

    #[test]
    fn biome_ids_follow_the_final_order_when_plains_is_inserted_last() {
        let mut app = registry_app();
        app.add_systems(
            PreStartup,
            (|mut biomes: ResMut<StartupBiomes>| {
                biomes.clear();
                let grove: &mut Biome = biomes
                    .insert(ident!("test:grove"), Biome::default())
                    .unwrap();
                grove.temperature = 0.25;
                biomes.insert(ident!("plains"), Biome::default()).unwrap();
            })
            .in_set(RegistrySetup),
        );
        app.update();

        let world = app.world();
        let biomes = world.resource::<BiomeRegistry>();
        let grove = biomes.index_of(ident!("test:grove")).unwrap();
        assert_eq!(grove.to_index(), 1);
        assert_eq!(biomes[grove].temperature, 0.25);
        assert_eq!(
            biomes.index_of(ident!("plains")),
            Some(biome::BiomeId::DEFAULT)
        );
        assert_eq!(
            world
                .resource::<RegistryCodec>()
                .entry_id("minecraft:worldgen/biome", "test:grove"),
            Some(1)
        );
    }

    #[test]
    fn plains_remains_the_default_after_reordering() {
        let mut app = registry_app();
        app.add_systems(
            PreStartup,
            (|mut biomes: ResMut<StartupBiomes>| {
                biomes.swap_to_front(ident!("desert"));
            })
            .in_set(RegistrySetup),
        );
        app.update();
        let world = app.world();
        assert_eq!(
            world.resource::<BiomeRegistry>().index_of(ident!("plains")),
            Some(biome::BiomeId::DEFAULT)
        );
        assert_eq!(
            world
                .resource::<RegistryCodec>()
                .registry(BiomeRegistry::KEY)[0]
                .name
                .as_str(),
            "minecraft:plains"
        );
    }

    #[test]
    #[should_panic(
        expected = "configure minecraft:dimension_type through its typed startup resource"
    )]
    fn setup_rejects_reinserting_a_typed_registry() {
        let mut app = registry_app();
        app.add_systems(
            PreStartup,
            (|mut codec: ResMut<StartupCodec>| {
                codec
                    .registries_mut()
                    .insert(DimensionTypeRegistry::KEY.into(), vec![]);
            })
            .in_set(RegistrySetup),
        );
        app.update();
    }

    #[test]
    fn startup_customizations_are_visible_before_login() {
        use bevy_ecs::component::Immutable;

        fn assert_immutable<T: Resource<Mutability = Immutable>>() {}
        assert_immutable::<RegistryCodec>();
        assert_immutable::<BiomeRegistry>();
        assert_immutable::<DimensionTypeRegistry>();

        let mut app = registry_app();
        app.add_systems(
            PreStartup,
            (|world: &World| {
                assert!(!world.contains_resource::<RegistryCodec>());
                assert!(!world.contains_resource::<BiomeRegistry>());
                assert!(!world.contains_resource::<DimensionTypeRegistry>());
            })
            .in_set(RegistrySetup),
        );
        app.add_systems(
            PreStartup,
            (|mut biomes: ResMut<StartupBiomes>,
              mut dimensions: ResMut<StartupDimensionTypes>,
              mut codec: ResMut<StartupCodec>| {
                for key in [BiomeRegistry::KEY, DimensionTypeRegistry::KEY] {
                    assert!(!codec.registries_mut().contains_key(key.as_str()));
                }
                assert!(biomes.get(ident!("plains")).is_some());
                assert!(dimensions.get(ident!("overworld")).is_some());
                biomes
                    .insert(ident!("test:grove"), Biome::default())
                    .unwrap();
                dimensions
                    .insert(ident!("test:sky"), DimensionType::default())
                    .unwrap();
            })
            .in_set(RegistrySetup),
        );
        app.add_systems(Startup, |world: &World| {
            assert!(!world.contains_resource::<StartupCodec>());
            assert!(!world.contains_resource::<StartupBiomes>());
            assert!(!world.contains_resource::<StartupDimensionTypes>());
            assert!(!world.contains_resource::<StartupTags>());

            let codec = world.resource::<RegistryCodec>();
            let biomes = world.resource::<BiomeRegistry>();
            let dimensions = world.resource::<DimensionTypeRegistry>();
            let biome = biomes.index_of(ident!("test:grove")).unwrap();
            let dimension = dimensions.index_of(ident!("test:sky")).unwrap();
            assert_eq!(
                codec.registry(BiomeRegistry::KEY)[biome.to_index()]
                    .name
                    .as_str(),
                "test:grove"
            );
            assert_eq!(
                codec.registry(DimensionTypeRegistry::KEY)[dimension.to_index()]
                    .name
                    .as_str(),
                "test:sky"
            );
        });
        app.update();
    }

    #[test]
    fn empty_dialog_tags_remain_dynamic_when_extended() {
        let mut app = registry_app();
        let mut tags = app.world_mut().resource_mut::<StartupTags>();
        assert!(!tags.static_groups.contains_key("minecraft:dialog"));
        let dialogs = tags.dynamic.get_mut("minecraft:dialog").unwrap();
        assert!(dialogs["minecraft:pause_screen_additions"].is_empty());
        let actions = dialogs.get_mut("minecraft:quick_actions").unwrap();
        assert!(actions.is_empty());
        actions.push(ident!("server_links").into());
        app.update();
        let dialogs = &app.world().resource::<TagsRegistry>().registries["minecraft:dialog"];
        assert!(dialogs["minecraft:pause_screen_additions"].is_empty());
        let id = dialogs["minecraft:quick_actions"][0].0;
        assert_eq!(
            app.world()
                .resource::<RegistryCodec>()
                .entry_id("minecraft:dialog", "minecraft:server_links"),
            Some(id)
        );
    }

    #[test]
    fn removing_startup_tags_keeps_dimension_references_bound() {
        use chunkedge_protocol::{PacketDecoder, packets::configuration::UpdateTagsS2c};

        for whole_group in [false, true] {
            let mut app = registry_app();
            let mut tags = app.world_mut().resource_mut::<StartupTags>();
            let timeline = "minecraft:timeline";
            let overworld = "minecraft:in_overworld";
            if whole_group {
                tags.dynamic.remove(timeline).unwrap();
            } else {
                tags.dynamic
                    .get_mut(timeline)
                    .unwrap()
                    .remove(overworld)
                    .unwrap();
            }
            app.update();

            let tags = app.world().resource::<TagsRegistry>();
            let mut decoder = PacketDecoder::new();
            decoder.queue_slice(tags.configuration_packet().unwrap());
            let frame = decoder.try_next_packet().unwrap().unwrap();
            let packet = frame.decode::<UpdateTagsS2c>().unwrap();
            assert!(packet.groups[timeline][overworld].is_empty());
        }
    }

    #[test]
    fn clearing_a_group_preserves_only_startup_tag_names() {
        use chunkedge_protocol::VarInt;

        let mut app = registry_app();
        let group = ident!("memory_module_type");
        let startup = ident!("test:startup");
        let runtime = ident!("test:runtime");
        app.world_mut()
            .resource_mut::<StartupTags>()
            .static_groups
            .entry(group.into())
            .or_default()
            .insert(startup.into(), vec![VarInt(0)]);
        app.update();
        app.world_mut()
            .resource_mut::<TagsRegistry>()
            .registries
            .get_mut(group.as_str())
            .unwrap()
            .insert(runtime.into(), vec![VarInt(0)]);
        app.update();
        app.world_mut()
            .resource_mut::<TagsRegistry>()
            .registries
            .remove(group.as_str());
        app.update();

        let tags = app.world().resource::<TagsRegistry>();
        let remaining = &tags.registries[group.as_str()];
        assert!(remaining[startup.as_str()].is_empty());
        assert!(!remaining.contains_key(runtime.as_str()));
    }

    #[test]
    fn clearing_timeline_tags_keeps_references_bound_in_both_phases() {
        use chunkedge_protocol::{
            PacketDecoder,
            packets::{configuration, play},
        };
        let mut app = registry_app();
        app.update();
        let timeline = "minecraft:timeline";
        let overworld = "minecraft:in_overworld";
        assert!(!app.world().resource::<TagsRegistry>().registries[timeline][overworld].is_empty());
        for whole_group in [false, true] {
            let mut tags = app.world_mut().resource_mut::<TagsRegistry>();
            if whole_group {
                tags.registries.remove(timeline).unwrap();
            } else {
                tags.registries
                    .get_mut(timeline)
                    .unwrap()
                    .remove(overworld)
                    .unwrap();
            }
            app.update();
            let tags = app.world().resource::<TagsRegistry>();
            let mut decoder = PacketDecoder::new();
            decoder.queue_slice(tags.configuration_packet().unwrap());
            decoder.queue_slice(tags.sync_tags_packet().unwrap());
            let frame = decoder.try_next_packet().unwrap().unwrap();
            let config = frame.decode::<configuration::UpdateTagsS2c>().unwrap();
            assert!(config.groups[timeline][overworld].is_empty());
            let frame = decoder.try_next_packet().unwrap().unwrap();
            let play = frame.decode::<play::UpdateTagsS2c>().unwrap();
            assert_eq!(play.groups, config.groups);
        }
    }

    #[test]
    fn startup_can_extend_default_biome_tags() {
        let mut app = registry_app();
        app.add_systems(
            PreStartup,
            (|mut tags: ResMut<StartupTags>, mut biomes: ResMut<StartupBiomes>| {
                biomes.remove(ident!("bamboo_jungle")).unwrap();
                biomes
                    .insert(ident!("test:mesa"), Biome::default())
                    .unwrap();
                tags.dynamic
                    .get_mut("minecraft:worldgen/biome")
                    .unwrap()
                    .get_mut("minecraft:is_badlands")
                    .unwrap()
                    .push(ident!("test:mesa").into());
            })
            .in_set(RegistrySetup),
        );
        app.update();
        let entries = app
            .world()
            .resource::<RegistryCodec>()
            .registry(BiomeRegistry::KEY);
        let tags = app.world().resource::<TagsRegistry>();
        let names = tags.registries["minecraft:worldgen/biome"]["minecraft:is_badlands"]
            .iter()
            .map(|id| entries[id.0 as usize].name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "minecraft:badlands",
                "minecraft:eroded_badlands",
                "minecraft:wooded_badlands",
                "test:mesa"
            ]
        );
    }

    #[test]
    fn default_tags_follow_final_registry_ids() {
        use chunkedge_protocol::{PacketDecoder, packets::configuration::UpdateTagsS2c};

        let mut app = registry_app();
        app.add_systems(
            PreStartup,
            (|mut codec: ResMut<StartupCodec>,
              mut tags: ResMut<StartupTags>,
              mut biomes: ResMut<StartupBiomes>| {
                codec.registry_mut(ident!("damage_type")).swap(0, 1);
                biomes.remove(ident!("wooded_badlands"));
                let group = tags.dynamic.get_mut("minecraft:worldgen/biome").unwrap();
                group.remove("minecraft:is_beach");
                group.insert(
                    ident!("minecraft:is_forest").into(),
                    vec![ident!("plains").into()],
                );
            })
            .in_set(RegistrySetup),
        );
        app.update();
        let codec = app.world().resource::<RegistryCodec>();
        let tags = app.world().resource::<TagsRegistry>();
        let mut decoder = PacketDecoder::new();
        decoder.queue_slice(tags.configuration_packet().unwrap());
        let frame = decoder.try_next_packet().unwrap().unwrap();
        let packet = frame.decode::<UpdateTagsS2c>().unwrap();
        let names = |registry: &str, tag: &str| {
            packet.groups[registry][tag]
                .iter()
                .map(|id| codec.registries()[registry][id.0 as usize].name.as_str())
                .collect::<Vec<_>>()
        };
        let biomes = "minecraft:worldgen/biome";
        assert_eq!(
            names(biomes, "minecraft:is_badlands"),
            ["minecraft:badlands", "minecraft:eroded_badlands"]
        );
        assert!(names(biomes, "minecraft:is_beach").is_empty());
        assert_eq!(names(biomes, "minecraft:is_forest"), ["minecraft:plains"]);
        let explosions = names("minecraft:damage_type", "minecraft:is_explosion");
        assert!(explosions.contains(&"minecraft:bad_respawn_point"));
        assert!(!explosions.contains(&"minecraft:arrow"));
    }
}
