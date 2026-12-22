use chunkedge_build_utils::{ident, rerun_if_changed};
use heck::ToPascalCase;
use proc_macro2::TokenStream;
use quote::quote;
use serde::Deserialize;

#[derive(Deserialize, Debug)]
struct Sound {
    id: u16,
    name: String,
}

pub(crate) fn build() -> anyhow::Result<TokenStream> {
    rerun_if_changed(["extracted/sounds.json"]);

    let sounds = serde_json::from_str::<Vec<Sound>>(include_str!("../extracted/sounds.json"))?;

    let sound_count = sounds.len();

    let sound_ids = crate::registry_ids("sound", sounds.iter().map(|sound| sound.id))?;

    let (sound_names, sound_variants): (Vec<_>, Vec<_>) = sounds
        .iter()
        .map(|sound| {
            (
                // TODO: put the full resource identifier in the extracted JSON.
                format!("minecraft:{}", sound.name),
                ident(sound.name.to_pascal_case()),
            )
        })
        .unzip();

    Ok(quote! {
        use chunkedge_ident::{Ident, ident};
        use crate::registry_id::RegistryId;

        #[doc = "Represents a sound from the game"]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
        #[repr(u16)]
        pub enum Sound {
            #(#sound_variants = #sound_ids,)*
        }

        static SOUNDS_BY_IDENT: phf::Map<&'static str, Sound> = phf::phf_map! {
            #(#sound_names => Sound::#sound_variants,)*
        };

        static SOUNDS_BY_ID: [Sound; #sound_count] = Sound::ALL;

        impl Sound {
            #[doc = "Constructs a sound from a raw sound ID."]
            #[doc = ""]
            #[doc = "If the given ID is invalid, `None` is returned."]
            pub const fn from_raw(id: u16) -> Option<Self> {
                crate::registry_id::lookup(&SOUNDS_BY_ID, id as u32)
            }

            #[doc = "Gets the raw sound ID from the sound"]
            pub const fn to_raw(self) -> u16 {
                self as u16
            }

            /// Construct a sound from its identifier.
            ///
            /// Returns `None` if the name is invalid.
            pub fn from_ident(id: Ident<&str>) -> Option<Self> {
                SOUNDS_BY_IDENT.get(id.as_str()).copied()
            }

            #[doc = "Gets the identifier of this sound."]
            pub const fn to_ident(self) -> Ident<&'static str> {
                match self {
                    #(Self::#sound_variants => ident!(#sound_names),)*
                }
            }

            #[doc = "An array of all sounds."]
            pub const ALL: [Self; #sound_count] = [#(Self::#sound_variants,)*];
        }


        impl From<Sound> for RegistryId {
            fn from(sound: Sound) -> Self {
                RegistryId::new(i32::from(sound.to_raw()))
            }
        }
    })
}
