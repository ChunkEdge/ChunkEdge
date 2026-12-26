use std::collections::BTreeMap;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use chunkedge_ident::Ident;
use chunkedge_nbt::{Compound, List, Value, compound};
use tracing::error;

use crate::RegistrySet;

pub(super) fn build(app: &mut App) {
    app.init_resource::<RegistryCodec>()
        .add_systems(PostStartup, cache_registry_codec.in_set(RegistrySet));
}

/// Contains the registry codec sent to all players while joining. This contains
/// information for biomes and dimensions among other things.
///
/// Generally, end users should not manipulate the registry codec directly. Use
/// one of the other registry resources instead.
/// Their entries replace the corresponding codec entries in [`PostStartup`],
/// before the codec freezes.
#[derive(Resource, Debug)]
pub struct RegistryCodec {
    registries: BTreeMap<Ident<String>, Vec<RegistryValue>>,
    frozen: bool,
    cached_codec: Compound,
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

    /// Returns the registry map for setup. Panics after the codec freezes.
    #[track_caller]
    pub fn registries_mut(&mut self) -> &mut BTreeMap<Ident<String>, Vec<RegistryValue>> {
        assert!(
            !self.frozen,
            "RegistryCodec is frozen. Configure registries during Startup."
        );
        &mut self.registries
    }

    /// Consumes the codec and returns its registry entries.
    pub fn into_registries(self) -> BTreeMap<Ident<String>, Vec<RegistryValue>> {
        self.registries
    }

    pub fn cached_codec(&self) -> &Compound {
        &self.cached_codec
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
            registries,
            frozen: false,
            cached_codec: Compound::new(),
        }
    }
}

fn cache_registry_codec(codec: ResMut<RegistryCodec>) {
    let codec = codec.into_inner();
    codec.frozen = true;

    for (reg_name, reg) in &codec.registries {
        let mut value = vec![];

        for (id, v) in reg.iter().enumerate() {
            value.push(compound! {
                "id" => id as i32,
                "name" => v.name.as_str(),
                "element" => v.element.clone(),
            });
        }

        let registry = compound! {
            "type" => reg_name.as_str(),
            "value" => List::Compound(value),
        };

        codec.cached_codec.insert(reg_name.as_str(), registry);
    }
}
