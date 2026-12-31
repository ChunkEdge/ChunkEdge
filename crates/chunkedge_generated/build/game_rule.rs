use std::collections::BTreeMap;

use chunkedge_build_utils::rerun_if_changed;
use heck::ToUpperCamelCase;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde::Deserialize;

#[derive(Deserialize)]
struct Misc {
    game_rule: BTreeMap<String, i32>,
}

pub(crate) fn build() -> anyhow::Result<TokenStream> {
    rerun_if_changed(["extracted/misc.json"]);
    let misc: Misc = serde_json::from_str(include_str!("../extracted/misc.json"))?;
    let (variants, ids): (Vec<_>, Vec<_>) = misc
        .game_rule
        .into_iter()
        .map(|(name, id)| (format_ident!("{}", name.to_upper_camel_case()), id))
        .unzip();

    Ok(quote! {
        /// Game rules in the built-in Minecraft registry.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(i32)]
        pub enum GameRule {
            #(#variants = #ids,)*
        }

        impl GameRule {
            pub const fn from_raw(id: i32) -> Option<Self> {
                match id {
                    #(#ids => Some(Self::#variants),)*
                    _ => None,
                }
            }

            pub const fn to_raw(self) -> i32 {
                self as i32
            }
        }
    })
}
