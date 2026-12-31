//! Serverbound custom payloads shared by configuration and play.
use std::borrow::Cow;
use std::io::Write;

use chunkedge_binary::{Bounded, Decode, Encode, RawBytes};
use chunkedge_ident::Ident;

/// Client-reported mods and their metadata. Neither is authenticated.
#[derive(Clone, Debug, Encode, Decode)]
pub struct ModList<'a> {
    pub entries: Bounded<Vec<ModEntry<'a>>, 8192>,
}

#[derive(Clone, Debug, Encode, Decode)]
pub struct ModEntry<'a> {
    pub id: Bounded<Ident<Cow<'a, str>>, 256>,
    pub properties: Bounded<Vec<ModProperty<'a>>, 32>,
}

#[derive(Clone, Debug, Encode, Decode)]
pub struct ModProperty<'a> {
    pub key: Bounded<Ident<Cow<'a, str>>, 64>,
    pub value: Bounded<&'a str, 128>,
}

/// Preserve the original bytes for plugin listeners while enforcing channel-specific bounds.
#[derive(Clone, Debug)]
pub struct ServerboundPayload<'a> {
    pub channel: Ident<Cow<'a, str>>,
    pub data: RawBytes<'a>,
}

impl ServerboundPayload<'_> {
    fn validate(&self) -> anyhow::Result<()> {
        let mut bytes = self.data.0;
        match self.channel.as_str() {
            "minecraft:mod_list" => {
                ModList::decode(&mut bytes)?;
            }
            "minecraft:brand" => {
                <&str>::decode(&mut bytes)?;
            }
            _ => {
                Bounded::<RawBytes, 32767>::decode(&mut bytes)?;
            }
        }
        anyhow::ensure!(bytes.is_empty(), "trailing custom payload bytes");
        Ok(())
    }
}

impl Encode for ServerboundPayload<'_> {
    fn encode(&self, mut w: impl Write) -> anyhow::Result<()> {
        self.validate()?;
        self.channel.encode(&mut w)?;
        self.data.encode(w)
    }
}

impl<'a> Decode<'a> for ServerboundPayload<'a> {
    fn decode(r: &mut &'a [u8]) -> anyhow::Result<Self> {
        let payload = Self {
            channel: Decode::decode(r)?,
            data: Decode::decode(r)?,
        };
        payload.validate()?;
        Ok(payload)
    }
}
