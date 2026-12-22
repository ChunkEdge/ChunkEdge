use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use chunkedge_build_utils::{ident, rerun_if_changed};
use heck::{ToPascalCase, ToShoutySnakeCase};
use proc_macro2::TokenStream;
use quote::quote;
use serde::Deserialize;

#[derive(Deserialize, Clone, Debug)]
struct TopLevel {
    blocks: Vec<Block>,
    shapes: Vec<Shape>,
    block_entity_types: Vec<BlockEntityKind>,
}

#[derive(Deserialize, Clone, Debug)]
struct Block {
    id: u16,
    item_id: u16,
    wall_variant_id: Option<u16>,
    translation_key: String,
    name: String,
    properties: Vec<Property>,
    default_state_id: u16,
    states: Vec<State>,
}

#[derive(Deserialize, Clone, Debug)]
struct BlockEntityKind {
    id: u32,
    ident: String,
    name: String,
}

#[derive(Deserialize, Clone, Debug)]
struct Property {
    name: String,
    values: Vec<String>,
}

#[derive(Deserialize, Clone, Debug)]
struct State {
    id: u16,
    luminance: u8,
    opaque: bool,
    replaceable: bool,
    has_fluid: bool,
    blocks_motion: bool,
    blocks_motion_no_leaves: bool,
    collision_shapes: Vec<u16>,
    block_entity_type: Option<u32>,
}

#[derive(Deserialize, Clone, Debug)]
struct Shape {
    min_x: f64,
    min_y: f64,
    min_z: f64,
    max_x: f64,
    max_y: f64,
    max_z: f64,
}

pub(crate) fn build() -> anyhow::Result<TokenStream> {
    rerun_if_changed(["extracted/blocks.json"]);

    let TopLevel {
        blocks,
        shapes,
        block_entity_types,
    } = serde_json::from_str(include_str!("../extracted/blocks.json"))?;

    let (block_kind_names, block_kind_variants): (Vec<_>, Vec<_>) = blocks
        .iter()
        .map(|block| (&block.name, ident(block.name.to_pascal_case())))
        .unzip();
    let block_kind_ids = blocks.iter().map(|block| block.id);
    let default_states = blocks.iter().map(|block| block.default_state_id);

    // Both lookup tables and the property calculations rely on dense, ordered IDs.
    let mut state_kinds = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        anyhow::ensure!(
            usize::from(block.id) == index,
            "expected block ID {index} for {}, got {}",
            block.name,
            block.id
        );
        anyhow::ensure!(
            block
                .states
                .iter()
                .any(|state| state.id == block.default_state_id),
            "default state {} does not belong to {}",
            block.default_state_id,
            block.name
        );
        for state in &block.states {
            anyhow::ensure!(
                usize::from(state.id) == state_kinds.len(),
                "expected state ID {} for {}, got {}",
                state_kinds.len(),
                block.name,
                state.id
            );
            state_kinds.push(&block_kind_variants[index]);
        }
    }

    let state_count = state_kinds.len();
    anyhow::ensure!(state_count > 0, "missing block states");
    let max_state_id = u16::try_from(state_count - 1)?;
    let word_count = state_count.div_ceil(64);
    let state_bitset = |matches: fn(&State) -> bool| {
        let mut words = vec![0_u64; word_count];
        for state in blocks.iter().flat_map(|block| &block.states) {
            if matches(state) {
                words[usize::from(state.id) / 64] |= 1_u64 << (state.id % 64);
            }
        }
        words
    };

    let fluid_states = state_bitset(|s| s.has_fluid);
    let opaque_states = state_bitset(|s| s.opaque);
    let replaceable_states = state_bitset(|s| s.replaceable);
    let motion_blocking_states = state_bitset(|s| s.blocks_motion);
    let motion_blocking_no_leaves_states = state_bitset(|s| s.blocks_motion_no_leaves);

    let kind_to_translation_key_arms = blocks
        .iter()
        .map(|b| {
            let kind = ident(b.name.to_pascal_case());
            let translation_key = &b.translation_key;
            quote! {
                Self::#kind => #translation_key,
            }
        })
        .collect::<TokenStream>();

    let state_to_luminance_arms = blocks
        .iter()
        .flat_map(|b| {
            b.states.iter().filter(|s| s.luminance != 0).map(|s| {
                let id = s.id;
                let luminance = s.luminance;
                quote! {
                    #id => #luminance,
                }
            })
        })
        .collect::<TokenStream>();

    let shapes = shapes.iter().map(|s| {
        let min_x = s.min_x;
        let min_y = s.min_y;
        let min_z = s.min_z;
        let max_x = s.max_x;
        let max_y = s.max_y;
        let max_z = s.max_z;
        quote! {
            Aabb::new_unchecked(
                DVec3::new(#min_x, #min_y, #min_z),
                DVec3::new(#max_x, #max_y, #max_z),
            )
        }
    });

    let shape_count = shapes.len();

    // Share identical ordered lists of shape indices across block states.
    let mut list_ids = BTreeMap::new();
    let mut shape_lists = Vec::new();
    let mut state_shape_lists = vec![0_u16; state_count];
    for state in blocks.iter().flat_map(|block| &block.states) {
        let indices = state.collision_shapes.as_slice();
        let list_id = match list_ids.entry(indices) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                anyhow::ensure!(
                    indices.iter().all(|&i| usize::from(i) < shape_count),
                    "invalid collision shape index for block state {}",
                    state.id
                );
                let id = u16::try_from(shape_lists.len())?;
                shape_lists.push(quote! { &[#(#indices),*] });
                entry.insert(id);
                id
            }
        };
        state_shape_lists[usize::from(state.id)] = list_id;
    }
    let shape_list_count = shape_lists.len();

    let get_arms = blocks
        .iter()
        .filter(|&b| !b.properties.is_empty())
        .map(|b| {
            let block_kind_name = ident(b.name.to_pascal_case());

            let arms = b
                .properties
                .iter()
                .map(|p| {
                    let prop_name = ident(p.name.to_pascal_case());
                    let min_state_id = b.states[0].id;
                    let product: u16 = b
                        .properties
                        .iter()
                        .rev()
                        .take_while(|&other| p.name != other.name)
                        .map(|p| p.values.len() as u16)
                        .product();

                    let values_count = p.values.len() as u16;

                    let arms = p.values.iter().enumerate().map(|(i, v)| {
                        let value_idx = i as u16;
                        let value_name = ident(v.to_pascal_case());
                        quote! {
                            #value_idx => Some(PropValue::#value_name),
                        }
                    }).collect::<TokenStream>();

                    quote! {
                        PropName::#prop_name => match (self.0 - #min_state_id) / #product % #values_count {
                            #arms
                            _ => unreachable!(),
                        },
                    }
                })
                .collect::<TokenStream>();

            quote! {
                BlockKind::#block_kind_name => match name {
                    #arms
                    _ => None,
                },
            }
        })
        .collect::<TokenStream>();

    let set_arms = blocks
        .iter()
        .filter(|&b| !b.properties.is_empty())
        .map(|b| {
            let block_kind_name = ident(b.name.to_pascal_case());

            let arms = b
                .properties
                .iter()
                .map(|p| {
                    let prop_name = ident(p.name.to_pascal_case());
                    let min_state_id = b.states[0].id;
                    let product: u16 = b
                        .properties
                        .iter()
                        .rev()
                        .take_while(|&other| p.name != other.name)
                        .map(|p| p.values.len() as u16)
                        .product();

                    let values_count = p.values.len() as u16;

                    let arms = p
                        .values
                        .iter()
                        .enumerate()
                        .map(|(i, v)| {
                            let val_idx = i as u16;
                            let val_name = ident(v.to_pascal_case());
                            quote! {
                                PropValue::#val_name =>
                                    Self(self.0 - (self.0 - #min_state_id) / #product % #values_count * #product
                                        + #val_idx * #product),
                            }
                        })
                        .collect::<TokenStream>();

                    quote! {
                        PropName::#prop_name => match val {
                            #arms
                            _ => self,
                        },
                    }
                })
                .collect::<TokenStream>();

            quote! {
                BlockKind::#block_kind_name => match name {
                    #arms
                    _ => self,
                },
            }
        })
        .collect::<TokenStream>();

    let default_block_states = blocks
        .iter()
        .map(|b| {
            let name = ident(b.name.to_shouty_snake_case());
            let state = b.default_state_id;
            let doc = format!("The default block state for `{}`.", b.name);
            quote! {
                #[doc = #doc]
                pub const #name: BlockState = BlockState(#state);
            }
        })
        .collect::<TokenStream>();

    let state_to_wall_variant_arms = blocks
        .iter()
        .filter(|b| b.wall_variant_id.is_some())
        .map(|b| {
            let block_name = ident(b.name.to_shouty_snake_case());
            let wall_block_name = ident(
                blocks[b.wall_variant_id.unwrap() as usize]
                    .name
                    .to_shouty_snake_case(),
            );
            quote! {
                BlockState::#block_name => Some(BlockState::#wall_block_name),
            }
        })
        .collect::<TokenStream>();

    let state_to_block_entity_type_arms = blocks
        .iter()
        .flat_map(|b| {
            b.states.iter().filter_map(|s| {
                let id = s.id;
                let block_entity_type = s.block_entity_type?;
                Some(quote! {
                    #id => Some(#block_entity_type),
                })
            })
        })
        .collect::<TokenStream>();

    let block_kind_props_arms = blocks
        .iter()
        .filter(|&b| !b.properties.is_empty())
        .map(|b| {
            let name = ident(b.name.to_pascal_case());
            let prop_names = b.properties.iter().map(|p| ident(p.name.to_pascal_case()));

            quote! {
                Self::#name => &[#(PropName::#prop_names,)*],
            }
        })
        .collect::<TokenStream>();

    let block_kind_to_item_kind_arms = blocks
        .iter()
        .map(|block| {
            let name = ident(block.name.to_pascal_case());
            let item_id = block.item_id;

            quote! {
                BlockKind::#name => #item_id,
            }
        })
        .collect::<TokenStream>();

    let block_kind_from_item_kind_arms = blocks
        .iter()
        .filter(|block| block.item_id != 0)
        .map(|block| {
            let name = ident(block.name.to_pascal_case());
            let item_id = block.item_id;

            quote! {
                #item_id => Some(BlockKind::#name),
            }
        })
        .collect::<TokenStream>();

    let block_kind_from_raw_arms = blocks
        .iter()
        .map(|block| {
            let name = ident(block.name.to_pascal_case());
            let id = block.id;

            quote! {
                #id => Some(BlockKind::#name),
            }
        })
        .collect::<TokenStream>();

    let (block_entity_idents, block_entity_variants): (Vec<_>, Vec<_>) = block_entity_types
        .iter()
        .map(|entity| (&entity.ident, ident(entity.name.to_pascal_case())))
        .unzip();
    let block_entity_docs = block_entity_types.iter().map(|entity| {
        format!(
            "The block entity type `{}` (ID {}).",
            entity.name, entity.id
        )
    });

    let block_entity_kind_from_id_arms = block_entity_types
        .iter()
        .map(|block_entity| {
            let id = block_entity.id;
            let name = ident(block_entity.name.to_pascal_case());

            quote! {
                #id => Some(Self::#name),
            }
        })
        .collect::<TokenStream>();

    let block_entity_kind_to_id_arms = block_entity_types
        .iter()
        .map(|block_entity| {
            let id = block_entity.id;
            let name = ident(block_entity.name.to_pascal_case());

            quote! {
                Self::#name => #id,
            }
        })
        .collect::<TokenStream>();

    let block_kind_count = blocks.len();

    let prop_names = blocks
        .iter()
        .flat_map(|b| b.properties.iter().map(|p| p.name.as_str()))
        .collect::<BTreeSet<_>>();

    let prop_name_variants = prop_names
        .iter()
        .map(|&name| ident(name.to_pascal_case()))
        .collect::<Vec<_>>();

    let prop_name_count = prop_names.len();

    let prop_values = blocks
        .iter()
        .flat_map(|b| b.properties.iter().flat_map(|p| &p.values))
        .map(|s| s.as_str())
        .collect::<BTreeSet<_>>();

    let prop_value_variants = prop_values
        .iter()
        .map(|val| ident(val.to_pascal_case()))
        .collect::<Vec<_>>();

    let prop_value_from_u16_arms = prop_values
        .iter()
        .filter_map(|v| v.parse::<u16>().ok())
        .map(|n| {
            let ident = ident(n.to_string());
            quote! {
                #n => Some(PropValue::#ident),
            }
        })
        .collect::<TokenStream>();

    let prop_value_to_u16_arms = prop_values
        .iter()
        .filter_map(|v| v.parse::<u16>().ok())
        .map(|n| {
            let ident = ident(n.to_string());
            quote! {
                PropValue::#ident => Some(#n),
            }
        })
        .collect::<TokenStream>();

    let prop_value_count = prop_values.len();

    Ok(quote! {
        use chunkedge_math::{Aabb, DVec3};
        use crate::registry_id::RegistryId;

        #[doc = "Represents the state of a block. This does not include block entity data such as"]
        #[doc = "the text on a sign, the design on a banner, or the content of a spawner."]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
        pub struct BlockState(u16);

        static STATE_KINDS: [BlockKind; #state_count] = {
            use BlockKind::*;
            [#(#state_kinds),*]
        };
        static DEFAULT_STATES: [BlockState; #block_kind_count] = [#(BlockState(#default_states)),*];

        static SHAPES: [Aabb; #shape_count] = [#(#shapes,)*];
        static SHAPE_LISTS: [&[u16]; #shape_list_count] = [#(#shape_lists,)*];
        static STATE_SHAPE_LISTS: [u16; #state_count] = [#(#state_shape_lists),*];

        // Keep one shared copy of each table even in unoptimized builds.
        type StateBitset = [u64; #word_count];
        static FLUID_STATES: StateBitset = [#(#fluid_states),*];
        static OPAQUE_STATES: StateBitset = [#(#opaque_states),*];
        static REPLACEABLE_STATES: StateBitset = [#(#replaceable_states),*];
        static MOTION_BLOCKING_STATES: StateBitset = [#(#motion_blocking_states),*];
        static MOTION_BLOCKING_NO_LEAVES_STATES: StateBitset = [#(#motion_blocking_no_leaves_states),*];

        impl BlockState {
            #[doc = "Returns the default block state for a given block type."]
            pub const fn from_kind(kind: BlockKind) -> Self {
                DEFAULT_STATES[kind.to_raw() as usize]
            }

            #[doc = "Constructs a block state from a raw block state ID."]
            #[doc = ""]
            #[doc = "If the given ID is invalid, `None` is returned."]
            pub const fn from_raw(id: u16) -> Option<Self> {
                if id <= #max_state_id {
                    Some(Self(id))
                } else {
                    None
                }
            }

            #[doc = "Returns the [`BlockKind`] of this block state."]
            pub const fn to_kind(self) -> BlockKind {
                STATE_KINDS[self.0 as usize]
            }

            #[doc = "Converts this block state to its underlying raw block state ID."]
            #[doc = ""]
            #[doc = "The original block state can be recovered with [`BlockState::from_raw`]."]
            pub const fn to_raw(self) -> u16 {
                self.0
            }

            #[doc = "Returns the maximum block state ID."]
            pub const fn max_raw() -> u16 {
                #max_state_id
            }

            #[doc = "Returns the wall variant of the block state."]
            #[doc = ""]
            #[doc = "If the given block state doesn't have a wall variant, `None` is returned."]
            pub const fn wall_block_id(self) -> Option<Self> {
                match self {
                    #state_to_wall_variant_arms
                    _ => None
                }
            }

            #[doc = "Gets the value of the property with the given name from this block."]
            #[doc = ""]
            #[doc = "If this block does not have the property, then `None` is returned."]
            pub const fn get(self, name: PropName) -> Option<PropValue> {
                match self.to_kind() {
                    #get_arms
                    _ => None
                }
            }

            #[doc = "Sets the value of a property on this block, returning the modified block."]
            #[doc = ""]
            #[doc = "If this block does not have the given property or the property value is invalid,"]
            #[doc = "then the original block is returned unchanged."]
            #[must_use]
            pub const fn set(self, name: PropName, val: PropValue) -> Self {
                match self.to_kind() {
                    #set_arms
                    _ => self,
                }
            }

            #[doc = "If this block is `air`, `cave_air` or `void_air`."]
            pub const fn is_air(self) -> bool {
                matches!(
                    self,
                    BlockState::AIR | BlockState::CAVE_AIR | BlockState::VOID_AIR
                )
            }

            // TODO: is_solid

            #[doc = "If this block is water or lava."]
            pub const fn is_liquid(self) -> bool {
                matches!(self.to_kind(), BlockKind::Water | BlockKind::Lava)
            }

            const fn in_bitset(self, states: &StateBitset) -> bool {
                states[self.0 as usize / 64] & (1_u64 << (self.0 % 64)) != 0
            }

            #[doc = "Whether this block state's fluid state is non-empty, including aquatic plants and waterlogged blocks."]
            pub const fn has_fluid(self) -> bool {
                self.in_bitset(&FLUID_STATES)
            }

            pub const fn is_opaque(self) -> bool {
                self.in_bitset(&OPAQUE_STATES)
            }

            pub const fn is_replaceable(self) -> bool {
                self.in_bitset(&REPLACEABLE_STATES)
            }

            pub const fn blocks_motion(self) -> bool {
                self.in_bitset(&MOTION_BLOCKING_STATES)
            }

            pub const fn blocks_motion_no_leaves(self) -> bool {
                self.in_bitset(&MOTION_BLOCKING_NO_LEAVES_STATES)
            }

            pub fn collision_shapes(self) -> impl ExactSizeIterator<Item = Aabb> + FusedIterator + Clone {
                let list_id = STATE_SHAPE_LISTS[self.0 as usize];
                SHAPE_LISTS[list_id as usize].iter().map(|&idx| SHAPES[idx as usize])
            }

            pub const fn luminance(self) -> u8 {
                match self.0 {
                    #state_to_luminance_arms
                    _ => 0,
                }
            }

            pub const fn block_entity_kind(self) -> Option<BlockEntityKind> {
                let kind = match self.0 {
                    #state_to_block_entity_type_arms
                    _ => None
                };

                match kind {
                    Some(id) => BlockEntityKind::from_id(id),
                    None => None,
                }
            }

            #default_block_states
        }

        #[doc = "An enumeration of all block kinds."]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
        #[repr(u16)]
        pub enum BlockKind {
            #(#block_kind_variants = #block_kind_ids,)*
        }

        static BLOCK_KINDS_BY_NAME: phf::Map<&'static str, BlockKind> = phf::phf_map! {
            #(#block_kind_names => BlockKind::#block_kind_variants,)*
        };

        impl BlockKind {
            /// Construct a block kind from its `snake_case` name.
            ///
            /// Returns `None` if the name is invalid.
            pub fn from_str(name: &str) -> Option<Self> {
                BLOCK_KINDS_BY_NAME.get(name).copied()
            }

            /// Get the `snake_case` name of this block kind.
            pub const fn to_str(self) -> &'static str {
                match self {
                    #(Self::#block_kind_variants => #block_kind_names,)*
                }
            }

            #[doc = "Returns the default block state for a given block kind."]
            pub const fn to_state(self) -> BlockState {
                BlockState::from_kind(self)
            }

            #[doc = "Returns a slice of all properties this block kind has."]
            pub const fn props(self) -> &'static [PropName] {
                match self {
                    #block_kind_props_arms
                    _ => &[],
                }
            }

            pub const fn translation_key(self) -> &'static str {
                match self {
                    #kind_to_translation_key_arms
                }
            }

            #[doc = "Converts a block kind to its corresponding item kind."]
            #[doc = ""]
            #[doc = "[`ItemKind::Air`] is used to indicate the absence of an item."]
            pub const fn to_item_kind(self) -> ItemKind {
                let id = match self {
                    #block_kind_to_item_kind_arms
                };

                // TODO: unwrap() is not const yet.
                match ItemKind::from_raw(id) {
                    Some(k) => k,
                    None => unreachable!(),
                }
            }

            #[doc = "Constructs a block kind from an item kind."]
            #[doc = ""]
            #[doc = "If the given item does not have a corresponding block, `None` is returned."]
            pub const fn from_item_kind(item: ItemKind) -> Option<Self> {
                // The "default" blocks are ordered before the other variants.
                // For instance, `torch` comes before `wall_torch` so this match
                // should do the correct thing.
                #[allow(unreachable_patterns)]
                match item.to_raw() {
                    #block_kind_from_item_kind_arms
                    _ => None,
                }
            }

            #[doc = "Constructs a block kind from a raw block kind ID."]
            #[doc = ""]
            #[doc = "If the given ID is invalid, `None` is returned."]
            pub const fn from_raw(id: u16) -> Option<Self> {
                match id {
                    #block_kind_from_raw_arms
                    _ => None,
                }
            }

            #[doc = "Converts this block kind to its underlying raw block kind ID."]
            #[doc = ""]
            #[doc = "The original block kind can be recovered with [`BlockKind::from_raw`]."]
            pub const fn to_raw(self) -> u16 {
                self as u16
            }

            #[doc = "An array of all block kinds."]
            pub const ALL: [Self; #block_kind_count] = [#(Self::#block_kind_variants,)*];
        }

        impl From<BlockKind> for RegistryId {
            fn from(kind: BlockKind) -> Self {
                RegistryId::new(i32::from(kind.to_raw()))
            }
        }

        /// The default block kind is `air`.
        impl Default for BlockKind {
            fn default() -> Self {
                Self::Air
            }
        }

        #[doc = "Contains all possible block state property names."]
        #[doc = ""]
        #[doc = "For example, `waterlogged`, `facing`, and `half` are all property names."]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
        pub enum PropName {
            #(#prop_name_variants,)*
        }

        static PROP_NAMES: phf::Map<&'static str, PropName> = phf::phf_map! {
            #(#prop_names => PropName::#prop_name_variants,)*
        };

        impl PropName {
            /// Construct a property name from its `snake_case` name.
            ///
            /// Returns `None` if the given name is not valid.
            pub fn from_str(name: &str) -> Option<Self> {
                PROP_NAMES.get(name).copied()
            }

            /// Get the `snake_case` name of this property name.
            pub const fn to_str(self) -> &'static str {
                match self {
                    #(Self::#prop_name_variants => #prop_names,)*
                }
            }

            #[doc = "An array of all property names."]
            pub const ALL: [Self; #prop_name_count] = [#(Self::#prop_name_variants,)*];
        }

        #[doc = "Contains all possible values that a block property might have."]
        #[doc = ""]
        #[doc = "For example, `upper`, `true`, and `2` are all property values."]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
        pub enum PropValue {
            #(#prop_value_variants,)*
        }

        static PROP_VALUES: phf::Map<&'static str, PropValue> = phf::phf_map! {
            #(#prop_values => PropValue::#prop_value_variants,)*
        };

        impl PropValue {
            /// Construct a property value from its `snake_case` name.
            ///
            /// Returns `None` if the given name is not valid.
            pub fn from_str(name: &str) -> Option<Self> {
                PROP_VALUES.get(name).copied()
            }

            /// Get the `snake_case` name of this property value.
            pub const fn to_str(self) -> &'static str {
                match self {
                    #(Self::#prop_value_variants => #prop_values,)*
                }
            }

            #[doc = "Converts a `u16` into a numeric property value."]
            #[doc = "Returns `None` if the given number does not have a"]
            #[doc = "corresponding property value."]
            pub const fn from_u16(n: u16) -> Option<Self> {
                match n {
                    #prop_value_from_u16_arms
                    _ => None,
                }
            }

            #[doc = "Converts this property value into a `u16` if it is numeric."]
            #[doc = "Returns `None` otherwise."]
            pub const fn to_u16(self) -> Option<u16> {
                match self {
                    #prop_value_to_u16_arms
                    _ => None,
                }
            }

            #[doc = "Converts a `bool` to a `True` or `False` property value."]
            pub const fn from_bool(b: bool) -> Self {
                if b {
                    Self::True
                } else {
                    Self::False
                }
            }

            #[doc = "Converts a `True` or `False` property value to a `bool`."]
            #[doc = ""]
            #[doc = "Returns `None` if this property value is not `True` or `False`"]
            pub const fn to_bool(self) -> Option<bool> {
                match self {
                    Self::True => Some(true),
                    Self::False => Some(false),
                    _ => None,
                }
            }

            #[doc = "An array of all property values."]
            pub const ALL: [Self; #prop_value_count] = [#(Self::#prop_value_variants,)*];
        }

        impl From<bool> for PropValue {
            fn from(b: bool) -> Self {
                Self::from_bool(b)
            }
        }

        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
        pub enum BlockEntityKind {
            #(
                #[doc = #block_entity_docs]
                #block_entity_variants,
            )*
        }

        static BLOCK_ENTITIES_BY_IDENT: phf::Map<&'static str, BlockEntityKind> = phf::phf_map! {
            #(#block_entity_idents => BlockEntityKind::#block_entity_variants,)*
        };

        impl BlockEntityKind {
            pub const fn from_id(num: u32) -> Option<Self> {
                match num {
                    #block_entity_kind_from_id_arms
                    _ => None
                }
            }

            pub const fn id(self) -> u32 {
                match self {
                    #block_entity_kind_to_id_arms
                }
            }

            pub fn from_ident(ident: Ident<&str>) -> Option<Self> {
                BLOCK_ENTITIES_BY_IDENT.get(ident.as_str()).copied()
            }

            pub fn ident(self) -> Ident<&'static str> {
                match self {
                    #(Self::#block_entity_variants => ident!(#block_entity_idents),)*
                }
            }
        }
    })
}
