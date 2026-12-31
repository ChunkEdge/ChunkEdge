use std::collections::{BTreeMap, BTreeSet};

use bevy_ecs::prelude::*;
use chunkedge_ident::Ident;
use chunkedge_nbt::value::ValueRef;
use chunkedge_nbt::{Compound, Value};
use tracing::error;

type EntryIds = BTreeMap<Ident<String>, BTreeMap<Ident<String>, i32>>;

/// Mutable registry definitions available during [`crate::RegistrySetup`].
/// During setup, biome and dimension entries live exclusively in
/// [`crate::StartupBiomes`] and [`crate::StartupDimensionTypes`]. Reinserting
/// either registry through [`Self::registries_mut`] fails startup.
#[derive(Resource, Debug)]
pub struct StartupCodec {
    registries: BTreeMap<Ident<String>, Vec<RegistryValue>>,
    synchronized: BTreeSet<Ident<String>>,
}

/// Final registry entries and network IDs sent to joining clients.
/// Only registry setup can produce a codec. Bevy rejects mutable access after setup.
///
/// ```compile_fail
/// use bevy_ecs::world::World;
/// use chunkedge_registry::RegistryCodec;
/// fn replace(world: &mut World, other: RegistryCodec) {
///     *world.resource_mut::<RegistryCodec>() = other;
/// }
/// ```
///
/// ```compile_fail
/// let codec = chunkedge_registry::RegistryCodec::default();
/// ```
#[derive(Resource, Debug)]
#[component(immutable)]
pub struct RegistryCodec {
    registries: BTreeMap<Ident<String>, Vec<RegistryValue>>,
    ids: EntryIds,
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
    pub fn entry_id(&self, registry: &str, name: &str) -> Option<i32> {
        self.ids.get(registry)?.get(name).copied()
    }

    pub fn registry(&self, registry_key: Ident<&str>) -> &Vec<RegistryValue> {
        self.registries
            .get(registry_key.as_str())
            .unwrap_or_else(|| panic!("missing registry for {registry_key}"))
    }
}

impl StartupCodec {
    pub(super) fn take_registry(&mut self, key: Ident<&str>) -> Vec<RegistryValue> {
        self.registries
            .remove(key.as_str())
            .unwrap_or_else(|| panic!("missing registry for {key}"))
    }

    pub(super) fn insert_typed(&mut self, key: Ident<&str>, entries: Vec<RegistryValue>) {
        assert!(
            !self.registries.contains_key(key.as_str()),
            "configure {key} through its typed startup resource"
        );
        self.registries.insert(key.into(), entries);
    }

    pub fn registries_mut(&mut self) -> &mut BTreeMap<Ident<String>, Vec<RegistryValue>> {
        &mut self.registries
    }

    pub fn registry(&self, registry_key: Ident<&str>) -> &Vec<RegistryValue> {
        self.registries
            .get(registry_key.as_str())
            .unwrap_or_else(|| panic!("missing registry for {registry_key}"))
    }

    /// # Panics
    ///
    /// Panics if the registry is missing.
    #[track_caller]
    pub fn registry_mut(&mut self, registry_key: Ident<&str>) -> &mut Vec<RegistryValue> {
        self.registries_mut()
            .get_mut(registry_key.as_str())
            .unwrap_or_else(|| panic!("missing registry for {registry_key}"))
    }
}

impl Default for StartupCodec {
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
        }
    }
}

impl StartupCodec {
    pub(super) fn finalize(self) -> RegistryCodec {
        let mut ids = BTreeMap::new();
        for (key, entries) in &self.registries {
            assert!(
                self.synchronized.contains(key),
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
        let codec = RegistryCodec {
            registries: self.registries,
            ids,
        };

        // Vanilla requires nonempty registries for variants and resolves specific
        // entries while building default components during login.
        let required: BTreeMap<&str, Vec<&str>> = serde_json::from_slice(include_bytes!(
            "../extracted/required_registry_entries.json"
        ))
        .expect("failed to decode required registry entries");
        for (registry, entries) in required {
            assert!(
                codec
                    .registries
                    .get(registry)
                    .is_some_and(|values| !values.is_empty()),
                "registry {registry} must contain at least one entry"
            );
            for name in entries {
                assert!(
                    codec.entry_id(registry, name).is_some(),
                    "registry {registry} is missing required entry {name}"
                );
            }
        }
        codec.validate_references();
        codec
    }
}

impl RegistryCodec {
    fn validate_references(&self) {
        let references: BTreeMap<&str, BTreeMap<&str, &str>> =
            serde_json::from_slice(include_bytes!("../extracted/registry_references.json"))
                .expect("failed to decode registry references");

        for (source, fields) in references {
            let Some(entries) = self.registries.get(source) else {
                continue;
            };
            for (path, target) in fields {
                let fields = path.split('/').skip(1).collect::<Vec<_>>();
                for entry in entries {
                    visit_references(entry.element.as_value_ref(), &fields, &|name| {
                        let name = Ident::new(name).expect("invalid registry reference");
                        assert!(
                            self.entry_id(target, name.as_str()).is_some(),
                            "{source} entry {} at {path} references missing {target} entry {name}",
                            entry.name
                        );
                    });
                }
            }
        }
    }
}

// Follow only fields where vanilla resolved a holder. Other strings, such as
// asset IDs, can have the same names as registry entries.
fn visit_references(value: ValueRef, path: &[&str], visit: &impl Fn(&str)) {
    match (value, path) {
        (ValueRef::String(name), []) => visit(name),
        (ValueRef::Compound(compound), [field, rest @ ..]) => {
            if let Some(child) = compound.get(*field) {
                visit_references(child.as_value_ref(), rest, visit);
            }
        }
        (ValueRef::List(items), ["*", rest @ ..]) => {
            for item in items {
                visit_references(item, rest, visit);
            }
        }
        _ => {}
    }
}
