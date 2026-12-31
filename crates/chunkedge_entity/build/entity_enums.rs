use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use heck::ToPascalCase;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::Value as JsonValue;

use super::{Entities, Metadata};

pub(super) fn build(metadata: &Metadata, entities: &Entities) -> anyhow::Result<TokenStream> {
    let enums = metadata
        .enums
        .iter()
        .filter(|(name, _)| {
            matches!(
                name.as_str(),
                "villager_type" | "villager_profession" | "humanoid_arm" | "pose"
            ) || name.ends_with("_state")
        })
        .chain(
            metadata
                .tracked_registries
                .iter()
                .filter(|(name, _)| name.as_str() != "painting_variant"),
        )
        .collect::<BTreeMap<_, _>>();
    let enum_keys = enums.keys().map(|name| name.as_str()).collect();
    let defaults = extracted_defaults(entities, &enum_keys)?;
    let mut output = TokenStream::new();

    let mut fields = Vec::new();
    let mut initializers = Vec::new();
    for (registry_name, entries) in enums {
        let rust_name = registry_name.to_pascal_case();
        let default_name = defaults
            .get(registry_name)
            .with_context(|| format!("missing default for {registry_name} in entities.json"))?;

        let mut sorted: Vec<_> = entries.iter().collect();
        sorted.sort_by_key(|(_, id)| **id);
        let mut names = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut variants = Vec::new();
        let mut registry_names = Vec::new();
        let mut found_default = false;

        for (name, id) in sorted {
            anyhow::ensure!(*id >= 0, "negative ID {id} in {registry_name}");
            anyhow::ensure!(ids.insert(*id), "duplicate ID {id} in {registry_name}");

            let local_name = name.strip_prefix("minecraft:").unwrap_or(name);
            let rust_variant = variant_name(name);
            anyhow::ensure!(
                names.insert(rust_variant.clone()),
                "duplicate Rust variant {rust_variant} in {registry_name}"
            );

            let variant = format_ident!("{rust_variant}");
            let key = format!("minecraft:{local_name}");
            registry_names.push(key);
            let is_default = local_name == default_name;
            found_default |= is_default;
            let default = is_default.then(|| quote!(#[default]));
            variants.push(quote! {
                #default
                #[packet(tag = #id)]
                #variant = #id,
            });
        }

        anyhow::ensure!(
            found_default,
            "default {default_name} is absent from {registry_name} in misc.json"
        );

        let enum_name = format_ident!("{rust_name}");
        if metadata.tracked_registries.contains_key(registry_name) {
            let registry = format!("minecraft:{registry_name}");
            let field = format_ident!("{registry_name}");
            let count = registry_names.len();
            anyhow::ensure!(
                ids.iter().copied().eq(0..count as i32),
                "non-contiguous IDs for {registry}"
            );
            fields.push(quote!(#field: [VarInt; #count],));
            initializers
                .push(quote!(#field: resolve_ids(codec, #registry, [#(#registry_names,)*]),));
            output.extend(quote! {
                impl #enum_name {
                    fn network_value(self, tables: &VariantTables) -> VarInt {
                        tables.#field[self as usize]
                    }
                }
            });
        }
        output.extend(quote! {
            #[repr(i32)]
            #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug, Encode, Decode)]
            pub enum #enum_name {
                #(#variants)*
            }
        });
    }

    output.extend(quote! {
        #[derive(Resource)]
        struct VariantTables {
            #(#fields)*
            painting_ids: [VarInt; PaintingVariant::ALL.len()],
            painting_sizes: Vec<chunkedge_math::UVec3>,
        }

        impl VariantTables {
            fn new(codec: Option<&RegistryCodec>) -> Self {
                Self {
                    #(#initializers)*
                    painting_ids: resolve_ids(codec, "minecraft:painting_variant", PaintingVariant::NAMES),
                    painting_sizes: hitbox::painting_sizes(codec),
                }
            }
        }
    });
    Ok(output)
}

fn extracted_defaults(
    entities: &Entities,
    enum_keys: &BTreeSet<&str>,
) -> anyhow::Result<BTreeMap<String, String>> {
    let mut defaults = BTreeMap::new();

    for (entity_name, entity) in entities {
        for field in &entity.fields {
            if field.kind == "villager_data" {
                for (registry_name, field_name) in [
                    ("villager_type", "type"),
                    ("villager_profession", "profession"),
                ] {
                    let value = field
                        .default_value
                        .get(field_name)
                        .and_then(JsonValue::as_str)
                        .with_context(|| {
                            format!("missing {field_name} in {entity_name} villager_data")
                        })?;
                    record_default(&mut defaults, registry_name, value)?;
                }
            } else if enum_keys.contains(field.kind.as_str()) {
                let value = field.default_value.as_str().with_context(|| {
                    format!("non-string {} default in {entity_name}", field.kind)
                })?;
                record_default(&mut defaults, &field.kind, value)?;
            }
        }
    }

    Ok(defaults)
}

fn record_default(
    defaults: &mut BTreeMap<String, String>,
    registry_name: &str,
    value: &str,
) -> anyhow::Result<()> {
    let local_name = value.strip_prefix("minecraft:").unwrap_or(value);
    if let Some(previous) = defaults.insert(registry_name.to_owned(), local_name.to_owned()) {
        anyhow::ensure!(
            previous == local_name,
            "conflicting defaults for {registry_name}: {previous} and {local_name}"
        );
    }
    Ok(())
}

pub(super) fn variant_name(name: &str) -> String {
    name.strip_prefix("minecraft:")
        .unwrap_or(name)
        .to_pascal_case()
}
