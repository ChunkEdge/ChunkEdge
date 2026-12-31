use chunkedge_build_utils::write_generated_file;

mod attributes;
mod block;
mod chunk_view;
mod command_argument_type;
mod game_rule;
mod item;
mod item_component_type;
mod packet_id;
mod particle_type;
mod sound;
mod status_effects;

/// Registry tables are indexed by raw ID, so validate the input in extraction order.
fn registry_ids<T: Copy + Into<usize>>(
    registry: &str,
    ids: impl Iterator<Item = T>,
) -> anyhow::Result<Vec<T>> {
    ids.enumerate()
        .map(|(expected, id)| {
            let actual = id.into();
            anyhow::ensure!(
                actual == expected,
                "expected {registry} ID {expected}, got {actual}"
            );
            Ok(id)
        })
        .collect()
}

pub fn main() -> anyhow::Result<()> {
    write_generated_file(attributes::build()?, "attributes.rs")?;
    write_generated_file(block::build()?, "block.rs")?;
    write_generated_file(item::build()?, "item.rs")?;
    write_generated_file(item_component_type::build()?, "item_component_type.rs")?;
    write_generated_file(sound::build()?, "sound.rs")?;
    write_generated_file(packet_id::build()?, "packet_id.rs")?;
    write_generated_file(particle_type::build()?, "particle_type.rs")?;
    write_generated_file(command_argument_type::build()?, "command_argument_type.rs")?;
    write_generated_file(chunk_view::build(), "chunk_view.rs")?;
    write_generated_file(game_rule::build()?, "game_rule.rs")?;
    write_generated_file(status_effects::build()?, "status_effects.rs")?;

    Ok(())
}
