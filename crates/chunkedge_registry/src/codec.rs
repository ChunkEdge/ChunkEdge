use std::collections::{BTreeMap, BTreeSet};

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use chunkedge_ident::Ident;
use chunkedge_nbt::{Compound, Value};
use tracing::error;

use crate::RegistrySet;

type EntryIds = BTreeMap<Ident<String>, BTreeMap<Ident<String>, i32>>;

pub(super) fn build(app: &mut App) {
    app.init_resource::<RegistryCodec>()
        .add_systems(PreStartup, freeze_registry_codec.in_set(RegistrySet));
}

/// The registries sent to joining clients. Entry order determines numeric IDs.
///
/// During [`crate::RegistrySetup`], edit biomes through [`crate::BiomeRegistry`] and dimension
/// types through [`crate::DimensionTypeRegistry`]. Edit other registries here.
///
/// After [`crate::RegistrySetup`], the biome and dimension type registries freeze and
/// replace their entries in this codec. The entire codec then freezes so
/// every client receives the same IDs and definitions.
#[derive(Resource, Debug)]
pub struct RegistryCodec {
    registries: BTreeMap<Ident<String>, Vec<RegistryValue>>,
    synchronized: BTreeSet<Ident<String>>,
    ids: Option<EntryIds>,
}

#[derive(Clone, Debug)]
pub struct RegistryValue {
    pub name: Ident<String>,
    pub element: Value,
}

impl RegistryCodec {
    /// All registry entries, grouped by registry name.
    pub fn registries(&self) -> &BTreeMap<Ident<String>, Vec<RegistryValue>> {
        &self.registries
    }

    /// Looks up a network ID by fully qualified registry and entry name.
    /// Before registration finishes the entries can still be reordered.
    pub fn entry_id(&self, registry: &str, name: &str) -> Option<i32> {
        if let Some(ids) = &self.ids {
            return ids.get(registry)?.get(name).copied();
        }
        self.registries
            .get(registry)?
            .iter()
            .position(|entry| entry.name.as_str() == name)
            .map(|id| id as i32)
    }

    /// Returns the registry map for setup. Panics after the codec freezes.
    /// Startup rejects unknown registries, duplicate entry names, and missing
    /// or empty variant registries.
    #[track_caller]
    pub fn registries_mut(&mut self) -> &mut BTreeMap<Ident<String>, Vec<RegistryValue>> {
        assert!(
            self.ids.is_none(),
            "RegistryCodec is frozen. Configure registries in RegistrySetup during PreStartup."
        );
        &mut self.registries
    }

    /// Consumes the codec and returns its registry entries.
    pub fn into_registries(self) -> BTreeMap<Ident<String>, Vec<RegistryValue>> {
        self.registries
    }

    pub fn registry(&self, registry_key: Ident<&str>) -> &Vec<RegistryValue> {
        self.registries
            .get(registry_key.as_str())
            .unwrap_or_else(|| panic!("missing registry for {registry_key}"))
    }

    /// # Panics
    ///
    /// Panics if the registry is missing or the codec has been frozen.
    #[track_caller]
    pub fn registry_mut(&mut self, registry_key: Ident<&str>) -> &mut Vec<RegistryValue> {
        self.registries_mut()
            .get_mut(registry_key.as_str())
            .unwrap_or_else(|| panic!("missing registry for {registry_key}"))
    }
}

impl Default for RegistryCodec {
    fn default() -> Self {
        let codec = include_bytes!("../extracted/registry_codec.json");
        let compound = serde_json::from_slice::<Compound>(codec)
            .expect("failed to decode vanilla registry codec");

        let mut registries = BTreeMap::new();

        for (k, v) in compound {
            let reg_name: Ident<String> = Ident::new(k).expect("invalid registry name").into();
            let mut reg_values = vec![];

            let Value::Compound(inner) = v else {
                error!("registry {reg_name} is not a compound");
                continue;
            };

            for (k, v) in inner {
                let name = match Ident::new(k) {
                    Ok(n) => n.into(),
                    Err(e) => {
                        error!("invalid registry value name \"{}\"", e.0);
                        continue;
                    }
                };

                reg_values.push(RegistryValue { name, element: v });
            }

            registries.insert(reg_name, reg_values);
        }

        Self {
            synchronized: registries.keys().cloned().collect(),
            registries,
            ids: None,
        }
    }
}

pub(super) fn freeze_registry_codec(mut codec: ResMut<RegistryCodec>) {
    // RegistryDataLoader only loads synchronized registries and requires
    // every animal, sound and painting variant registry to be nonempty.
    for key in &codec.synchronized {
        if key.as_str().ends_with("_variant") {
            assert!(
                codec
                    .registries
                    .get(key)
                    .is_some_and(|entries| !entries.is_empty()),
                "variant registry {key} must contain at least one entry"
            );
        }
    }
    let mut ids = BTreeMap::new();
    for (key, entries) in &codec.registries {
        assert!(
            codec.synchronized.contains(key),
            "vanilla does not synchronize registry {key}"
        );
        let mut names = BTreeMap::new();
        for (id, entry) in entries.iter().enumerate() {
            assert!(
                names.insert(entry.name.clone(), id as i32).is_none(),
                "duplicate entry {} in registry {key}",
                entry.name
            );
        }
        ids.insert(key.clone(), names);
    }
    codec.ids = Some(ids);
}
