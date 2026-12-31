use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::sync::Arc;

use chunkedge_binary::Encode;
use chunkedge_nbt::Compound;
use chunkedge_protocol::encode::{PacketBatch, PacketWriter, WritePacket};
use chunkedge_protocol::packets::play::level_chunk_with_light_s2c::{
    ChunkDataBlockEntity, HeightMap, HeightMapKind,
};
use chunkedge_protocol::packets::play::section_blocks_update_s2c::ChunkDeltaUpdateEntry;
use chunkedge_protocol::packets::play::{
    BlockEntityDataS2c, BlockUpdateS2c, LevelChunkWithLightS2c, SectionBlocksUpdateS2c,
};
use chunkedge_protocol::{
    BlockPos, BlockState, ChunkPos, ChunkSectionPos, FixedArray, VariableBitSet,
};
use chunkedge_registry::biome::BiomeId;
use parking_lot::Mutex; // Using nonstandard mutex to avoid poisoning API.

use super::block_entity::client_update_tag;
use super::chunk::{
    BiomeContainer, BlockStateContainer, Chunk, SECTION_BLOCK_COUNT, bit_width, check_biome_oob,
    check_block_oob, check_section_oob, section_index,
};
use super::paletted_container::PalettedContainer;
use super::unloaded::{self, UnloadedChunk};
use super::{ChunkLayerInfo, ChunkLayerMessages, LocalMsg, Recipients};

#[derive(Debug)]
pub struct LoadedChunk {
    /// Each client that received this chunk owns one additional strong reference.
    /// This chunk owns the original reference, which is excluded from the count.
    viewers: Arc<()>,
    /// Block and biome data for the chunk.
    sections: Box<[Section]>,
    /// Bits per biome ID when a section uses direct biome ID mapping.
    biome_bits: usize,
    /// Sky light data for the chunk. Light sections have one extra section at
    /// the top and bottom to account for skylight changes above and below the
    /// chunk.
    sky_light_sections: Box<[LightSection]>,
    /// Block light data for the chunk. Light sections have one extra section at
    /// the top and bottom to account for light changes above and below the
    /// chunk.
    block_light_sections: Box<[LightSection]>,
    /// The block entities in this chunk.
    block_entities: BTreeMap<u32, Compound>,
    /// The set of block entities that have been modified this tick.
    changed_block_entities: BTreeSet<u32>,
    /// If any biomes in this chunk have been modified this tick.
    changed_biomes: bool,
    /// Caches the initialization packet or its encoding error. Clear this
    /// whenever the encoded representation changes, even without viewers.
    cached_init_packets: Mutex<PacketBatch>,
}

/// One-based heights relative to the chunk bottom. Zero means no match.
struct Heightmaps {
    /// The `WORLD_SURFACE` heightmap for this chunk, which stores the
    /// height of the highest non-air block in each column.
    ///
    /// `WORLD_SURFACE` cosiders:
    ///
    /// All blocks other than air, cave air and void air. To determine if a
    /// beacon beam is obstructed.
    ///
    /// [Minecraft Wiki `WORLD_SURFACE`](https://minecraft.wiki/w/Java_Edition_protocol/Chunk_format#Heightmap_structure:~:text=WORLD%5FSURFACE)
    world_surface: [u32; 16 * 16],
    /// The `MOTION_BLOCKING` heightmap for this chunk, which stores
    /// the height of the highest non motion-blocking block in each column.
    ///
    /// `MOTION_BLOCKING` considers:
    ///
    /// "Solid" blocks, except bamboo saplings and cactuses; fluids. To
    /// determine where to display rain and snow.
    ///
    /// [Minecraft Wiki `MOTION_BLOCKING`](https://minecraft.wiki/w/Java_Edition_protocol/Chunk_format#Heightmap_structure:~:text=MOTION%5FBLOCKING)
    motion_blocking: [u32; 16 * 16],
    /// The `MOTION_BLOCKING_NO_LEAVES` heightmap for this chunk,
    /// which stores the height of the highest non motion-blocking and non-leaf
    /// block in each column.
    ///
    /// `MOTION_BLOCKING_NO_LEAVES` is the same as `MOTION_BLOCKING`, but also
    /// considers leaf blocks to be non-blocking.
    ///
    /// [Minecraft Wiki `MOTION_BLOCKING_NO_LEAVES`](https://minecraft.wiki/w/Java_Edition_protocol/Chunk_format#Heightmap_structure:~:text=MOTION%5FBLOCKING%5FNO%5FLEAVES)
    motion_blocking_no_leaves: [u32; 16 * 16],
}

#[derive(Clone, Debug, Default)]
pub struct Section {
    block_states: BlockStateContainer,
    biomes: BiomeContainer,
    /// Contains modifications for the update section packet. (Or the regular
    /// block update packet if len == 1).
    updates: Vec<ChunkDeltaUpdateEntry>,
}

impl Section {
    /// Count both (blocks and fluids) packet fields in one pass over the packed block states.
    fn block_counts(&self) -> (u16, u16) {
        if let PalettedContainer::Single(state) = self.block_states {
            let count = SECTION_BLOCK_COUNT as u16;
            return (
                u16::from(!state.is_air()) * count,
                u16::from(state.has_fluid()) * count,
            );
        }

        let mut blocks = 0;
        let mut fluids = 0;
        for i in 0..SECTION_BLOCK_COUNT {
            let state = self.block_states.get(i);
            blocks += u16::from(!state.is_air());
            fluids += u16::from(state.has_fluid());
        }
        (blocks, fluids)
    }
}

/// Enum describing the light contents of a data section.
///
/// We need to differentiate between [`LightSection::NotSet`] and
/// [`LightSection::FullyDark`]. This is because, for sky light,
/// [`LightSection::NotSet`] could mean the section is either fully lit or fully
/// dark, and the client should deduce that from the sky light data that is
/// included.
#[derive(Clone, Debug, Default)]
pub enum LightSection {
    #[default]
    NotSet,
    FullyDark,
    FullData(Box<[u8; 2048]>),
}

impl LightSection {
    /// Create a new section of light data with the given raw byte array
    pub fn from_data(data: [u8; 2048]) -> Self {
        Self::FullData(Box::new(data))
    }
}

impl LoadedChunk {
    pub(crate) fn new(height: u32, biome_registry_len: usize) -> Self {
        let section_count = height as usize / 16;
        let light_section_count = section_count + 2;
        Self {
            viewers: Arc::new(()),
            sections: vec![Section::default(); section_count].into(),
            biome_bits: bit_width(biome_registry_len.saturating_sub(1)),
            // We don't have a full lighting engine implemented so we set all sky light to be
            // NotSet so that no light data is sent to the client and we rely
            // on a hack that sets ambient light to full brightness for all dimensions
            // to make the chunks appear fully lit. We don't send a full light section filled with
            // 0xFF here, instead of the ambient light hack, because this is extremely unoptimized
            // in terms of memory consumption and crashes the many_players_spread_out
            // benchmark/test.
            sky_light_sections: vec![LightSection::NotSet; light_section_count].into(),
            // We don't have a full lighting engine implemented so we set all block light to be
            // fully dark.
            block_light_sections: vec![LightSection::FullyDark; light_section_count].into(),
            block_entities: BTreeMap::new(),
            changed_block_entities: BTreeSet::new(),
            changed_biomes: false,
            cached_init_packets: Mutex::default(),
        }
    }

    /// Sets the content of this chunk to the supplied [`UnloadedChunk`]. The
    /// given unloaded chunk is [resized] to match the height of this loaded
    /// chunk prior to insertion.
    ///
    /// The previous chunk data is returned.
    ///
    /// [resized]: UnloadedChunk::set_height
    pub(crate) fn insert(&mut self, mut chunk: UnloadedChunk) -> UnloadedChunk {
        chunk.set_height(self.height());

        let old_sections = self
            .sections
            .iter_mut()
            .zip(chunk.sections)
            .map(|(sect, mut other_sect)| {
                other_sect.biomes.pack_global_ids(self.biome_bits);
                sect.updates.clear();

                unloaded::Section {
                    block_states: mem::replace(&mut sect.block_states, other_sect.block_states),
                    biomes: mem::replace(&mut sect.biomes, other_sect.biomes),
                }
            })
            .collect();
        let old_block_entities = mem::replace(&mut self.block_entities, chunk.block_entities);
        self.changed_block_entities.clear();
        self.changed_biomes = false;
        self.cached_init_packets.get_mut().clear();
        self.assert_no_changes();

        UnloadedChunk {
            sections: old_sections,
            block_entities: old_block_entities,
        }
    }

    pub(crate) fn remove(&mut self) -> UnloadedChunk {
        let old_sections = self
            .sections
            .iter_mut()
            .map(|sect| {
                sect.updates.clear();

                unloaded::Section {
                    block_states: mem::take(&mut sect.block_states),
                    biomes: mem::take(&mut sect.biomes),
                }
            })
            .collect();
        let old_block_entities = mem::take(&mut self.block_entities);
        self.changed_block_entities.clear();
        self.changed_biomes = false;
        self.cached_init_packets.get_mut().clear();

        self.assert_no_changes();

        UnloadedChunk {
            sections: old_sections,
            block_entities: old_block_entities,
        }
    }

    /// Returns the number of clients that have this chunk loaded.
    pub fn viewer_count(&self) -> u32 {
        (Arc::strong_count(&self.viewers) - 1) as u32
    }

    pub(crate) fn viewer_token(&self) -> Arc<()> {
        Arc::clone(&self.viewers)
    }

    /// Performs the changes necessary to prepare this chunk for client updates.
    /// - Chunk change messages are written to the layer.
    /// - Recorded changes are cleared.
    pub(crate) fn update_pre_client(
        &mut self,
        pos: ChunkPos,
        info: &ChunkLayerInfo,
        messages: &mut ChunkLayerMessages,
    ) {
        if self.viewer_count() == 0 {
            // The last viewer may have disconnected after these changes were
            // recorded. Future viewers receive the current state in full.
            for section in &mut self.sections {
                section.updates.clear();
            }
            self.changed_block_entities.clear();
            self.changed_biomes = false;
            return;
        }

        // Block states
        for (sect_y, sect) in self.sections.iter_mut().enumerate() {
            match sect.updates.as_slice() {
                &[] => {}
                &[entry] => {
                    let global_x = pos.x * 16 + i32::from(entry.off_x());
                    let global_y = info.min_y + sect_y as i32 * 16 + i32::from(entry.off_y());
                    let global_z = pos.z * 16 + i32::from(entry.off_z());

                    messages.send_packets(info.threshold, Recipients::View(pos), None, |writer| {
                        writer.write_packet(&BlockUpdateS2c {
                            position: BlockPos::new(global_x, global_y, global_z),
                            block_id: BlockState::from_raw(entry.block_state() as u16).unwrap(),
                        })
                    });
                }
                entries => {
                    let chunk_sect_pos = ChunkSectionPos {
                        x: pos.x,
                        y: sect_y as i32 + info.min_y.div_euclid(16),
                        z: pos.z,
                    };

                    messages.send_packets(info.threshold, Recipients::View(pos), None, |writer| {
                        writer.write_packet(&SectionBlocksUpdateS2c {
                            chunk_sect_pos,
                            blocks: Cow::Borrowed(entries),
                        })
                    });
                }
            }

            sect.updates.clear();
        }

        // Block entities
        for &idx in &self.changed_block_entities {
            let Some(nbt) = self.block_entities.get(&idx) else {
                continue;
            };

            let x = idx % 16;
            let z = (idx / 16) % 16;
            let y = idx / 16 / 16;

            let state = self.sections[y as usize / 16]
                .block_states
                .get(idx as usize % SECTION_BLOCK_COUNT);

            let Some(kind) = state.block_entity_kind() else {
                continue;
            };

            let global_x = pos.x * 16 + x as i32;
            let global_y = info.min_y + y as i32;
            let global_z = pos.z * 16 + z as i32;

            messages.send_packets(info.threshold, Recipients::View(pos), None, |writer| {
                writer.write_packet(&BlockEntityDataS2c {
                    location: BlockPos::new(global_x, global_y, global_z),
                    kind,
                    data: client_update_tag(state, nbt),
                })
            });
        }

        self.changed_block_entities.clear();

        // Biomes
        if self.changed_biomes {
            self.changed_biomes = false;

            messages.send_after_packets(LocalMsg::ChangeBiome { pos }, |buf| {
                for sect in &self.sections {
                    sect.biomes
                        .encode_mc_format(bytes::BufMut::writer(&mut *buf))
                        .expect("paletted container encode should always succeed");
                }
            });
        }

        // All changes should be cleared.
        self.assert_no_changes();
    }

    /// Scan each column once, recording the first match for each heightmap.
    fn build_heightmaps(&self) -> Heightmaps {
        let mut maps = Heightmaps {
            world_surface: [0; 256],
            motion_blocking: [0; 256],
            motion_blocking_no_leaves: [0; 256],
        };
        let mut remaining = 256;

        for (section_y, section) in self.sections.iter().enumerate().rev() {
            let base_y = section_y as u32 * 16;
            if let PalettedContainer::Single(state) = &section.block_states {
                if state.is_air() {
                    continue;
                }

                // Only the top layer of a uniform section can contribute.
                let fill = |map: &mut [u32; 256]| {
                    for height in map {
                        if *height == 0 {
                            *height = base_y + 16;
                        }
                    }
                };
                fill(&mut maps.world_surface);
                if state.blocks_motion() || state.has_fluid() {
                    fill(&mut maps.motion_blocking);
                }
                if state.blocks_motion_no_leaves() || state.has_fluid() {
                    fill(&mut maps.motion_blocking_no_leaves);
                    break;
                }
                continue;
            }

            for column in 0..256 {
                // A match for the strictest map also satisfies the other two.
                if maps.motion_blocking_no_leaves[column] != 0 {
                    continue;
                }
                for y in (0..16).rev() {
                    let state = section.block_states.get(column + y * 16 * 16);
                    if state.is_air() {
                        continue;
                    }

                    let height = base_y + y as u32 + 1;
                    if maps.world_surface[column] == 0 {
                        maps.world_surface[column] = height;
                    }
                    let fluid = state.has_fluid();
                    if maps.motion_blocking[column] == 0 && (state.blocks_motion() || fluid) {
                        maps.motion_blocking[column] = height;
                    }
                    if state.blocks_motion_no_leaves() || fluid {
                        maps.motion_blocking_no_leaves[column] = height;
                        remaining -= 1;
                        if remaining == 0 {
                            return maps;
                        }
                        break;
                    }
                }
            }
        }

        maps
    }

    /// Encodes a given heightmap into the packed long-array format used in
    /// `LevelChunkWithLightS2c`.
    fn encode_heightmap(heightmap: &[u32; 16 * 16], world_height: u32) -> Vec<i64> {
        let bits_per_entry = (u32::BITS - world_height.leading_zeros()).max(1);
        let entries_per_long = i64::BITS / bits_per_entry;
        let longs_per_packet =
            (16 * 16) / entries_per_long + u32::from((16 * 16) % entries_per_long != 0);

        let mut data: Vec<i64> = vec![0; longs_per_packet as usize];

        for (idx, y) in heightmap.iter().enumerate() {
            debug_assert!(*y <= world_height);

            let long_idx = idx / entries_per_long as usize;
            let bit_offset = (idx % entries_per_long as usize) as u32 * bits_per_entry;
            data[long_idx] |= i64::from(*y) << bit_offset;
        }

        data
    }

    fn fill_light_data(
        light: &LightSection,
        light_arrays: &mut Vec<FixedArray<u8, 2048>>,
        light_mask: &mut VariableBitSet,
        empty_light_mask: &mut VariableBitSet,
        i: usize,
        is_block_light: bool,
    ) {
        match light {
            LightSection::NotSet => {
                // For sky light, the client will deduce this section to be either fully lit or
                // fully dark based on the presence of light data in other light sections in the
                // chunk.
                if is_block_light {
                    empty_light_mask.set(i);
                }
            }
            LightSection::FullyDark => {
                empty_light_mask.set(i);
            }
            LightSection::FullData(data) => {
                light_arrays.push(FixedArray(**data));
                light_mask.set(i);
            }
        }
    }

    /// Writes the packet data needed to initialize this chunk.
    pub(crate) fn write_init_packets(
        &self,
        mut writer: impl WritePacket,
        pos: ChunkPos,
        info: &ChunkLayerInfo,
    ) {
        let mut init_packets = self.cached_init_packets.lock();

        if init_packets.is_empty() {
            let Heightmaps {
                world_surface,
                motion_blocking,
                motion_blocking_no_leaves,
            } = self.build_heightmaps();
            let world_height = self.height();

            let heightmaps = vec![
                HeightMap {
                    kind: HeightMapKind::WorldSurface,
                    data: LoadedChunk::encode_heightmap(&world_surface, world_height),
                },
                HeightMap {
                    kind: HeightMapKind::MotionBlocking,
                    data: LoadedChunk::encode_heightmap(&motion_blocking, world_height),
                },
                HeightMap {
                    kind: HeightMapKind::MotionBlockingNoLeaves,
                    data: LoadedChunk::encode_heightmap(&motion_blocking_no_leaves, world_height),
                },
            ];

            let mut blocks_and_biomes: Vec<u8> = vec![];

            let light_section_count = self.sections.len() + 2;

            let mut sky_light_mask = VariableBitSet::default();
            let mut empty_sky_light_mask = VariableBitSet::default();
            let mut block_light_mask = VariableBitSet::default();
            let mut empty_block_light_mask = VariableBitSet::default();

            let mut sky_light_arrays = Vec::with_capacity(light_section_count);
            let mut block_light_arrays = Vec::with_capacity(light_section_count);

            for (i, sky_light) in self.sky_light_sections.iter().enumerate() {
                LoadedChunk::fill_light_data(
                    sky_light,
                    &mut sky_light_arrays,
                    &mut sky_light_mask,
                    &mut empty_sky_light_mask,
                    i,
                    false,
                );
            }

            for (i, block_light) in self.block_light_sections.iter().enumerate() {
                LoadedChunk::fill_light_data(
                    block_light,
                    &mut block_light_arrays,
                    &mut block_light_mask,
                    &mut empty_block_light_mask,
                    i,
                    true,
                );
            }

            for sect in &self.sections {
                let (blocks, fluids) = sect.block_counts();
                blocks.encode(&mut blocks_and_biomes).unwrap();
                fluids.encode(&mut blocks_and_biomes).unwrap();

                sect.block_states
                    .encode_mc_format(&mut blocks_and_biomes)
                    .expect("paletted container encode should always succeed");

                sect.biomes
                    .encode_mc_format(&mut blocks_and_biomes)
                    .expect("paletted container encode should always succeed");
            }

            let block_entities: Vec<_> = self
                .block_entities
                .iter()
                .filter_map(|(&idx, nbt)| {
                    let x = idx % 16;
                    let z = idx / 16 % 16;
                    let y = idx / 16 / 16;

                    let state = self.sections[y as usize / 16]
                        .block_states
                        .get(idx as usize % SECTION_BLOCK_COUNT);

                    state.block_entity_kind().map(|kind| ChunkDataBlockEntity {
                        packed_xz: ((x << 4) | z) as i8,
                        y: y as i16 + info.min_y as i16,
                        kind,
                        data: client_update_tag(state, nbt),
                    })
                })
                .collect();

            let mut cache = PacketWriter::new(&mut init_packets, info.threshold);
            cache.write_packet(&LevelChunkWithLightS2c {
                pos,
                heightmaps: Cow::Owned(heightmaps),
                blocks_and_biomes: blocks_and_biomes.as_slice().into(),
                block_entities: Cow::Owned(block_entities),
                sky_light_mask: Cow::Borrowed(&sky_light_mask),
                block_light_mask: Cow::Borrowed(&block_light_mask),
                empty_sky_light_mask: Cow::Borrowed(&empty_sky_light_mask),
                empty_block_light_mask: Cow::Borrowed(&empty_block_light_mask),
                sky_light_arrays: Cow::Borrowed(&sky_light_arrays),
                block_light_arrays: Cow::Borrowed(&block_light_arrays),
            });
        }

        writer.write_packet_batch(init_packets.as_bytes());
    }

    /// Asserts that no changes to this chunk are currently recorded.
    #[track_caller]
    fn assert_no_changes(&self) {
        #[cfg(debug_assertions)]
        {
            assert!(!self.changed_biomes);
            assert!(self.changed_block_entities.is_empty());

            for sect in &self.sections {
                assert!(sect.updates.is_empty());
            }
        }
    }
}

impl Chunk for LoadedChunk {
    fn height(&self) -> u32 {
        self.sections.len() as u32 * 16
    }

    fn block_state(&self, x: u32, y: u32, z: u32) -> BlockState {
        check_block_oob(self, x, y, z);

        let idx = section_index::<16>(x, y, z);
        self.sections[y as usize / 16].block_states.get(idx)
    }

    fn set_block_state(&mut self, x: u32, y: u32, z: u32, block: BlockState) -> BlockState {
        check_block_oob(self, x, y, z);

        let sect_y = y / 16;
        let sect = &mut self.sections[sect_y as usize];
        let idx = section_index::<16>(x, y, z);

        let old_block = sect.block_states.set(idx, block);

        if block != old_block {
            self.cached_init_packets.get_mut().clear();

            if Arc::strong_count(&self.viewers) > 1 {
                sect.updates.push(
                    ChunkDeltaUpdateEntry::new()
                        .with_off_x(x as u8)
                        .with_off_y((y % 16) as u8)
                        .with_off_z(z as u8)
                        .with_block_state(block.to_raw().into()),
                );
            }
        }

        old_block
    }

    fn fill_block_state_section(&mut self, sect_y: u32, block: BlockState) {
        check_section_oob(self, sect_y);

        let sect = &mut self.sections[sect_y as usize];

        if matches!(sect.block_states, PalettedContainer::Single(b) if b == block) {
            return;
        }

        // Replacing a palette can change the encoding even if every block
        // already has the requested state.
        self.cached_init_packets.get_mut().clear();

        if Arc::strong_count(&self.viewers) > 1 {
            let replace_all = matches!(sect.block_states, PalettedContainer::Single(_));
            if replace_all {
                // All previous modifications in this section will be overwritten.
                sect.updates.clear();
                sect.updates.reserve_exact(SECTION_BLOCK_COUNT);
            }

            for z in 0..16 {
                for x in 0..16 {
                    for y in 0..16 {
                        if replace_all
                            || block != sect.block_states.get(section_index::<16>(x, y, z))
                        {
                            sect.updates.push(
                                ChunkDeltaUpdateEntry::new()
                                    .with_off_x(x as u8)
                                    .with_off_y(y as u8)
                                    .with_off_z(z as u8)
                                    .with_block_state(block.to_raw().into()),
                            );
                        }
                    }
                }
            }
        }

        sect.block_states.fill(block);
    }

    fn block_entity(&self, x: u32, y: u32, z: u32) -> Option<&Compound> {
        check_block_oob(self, x, y, z);

        let idx = x + z * 16 + y * 16 * 16;
        self.block_entities.get(&idx)
    }

    fn block_entity_mut(&mut self, x: u32, y: u32, z: u32) -> Option<&mut Compound> {
        check_block_oob(self, x, y, z);

        let idx = x + z * 16 + y * 16 * 16;

        if let Some(be) = self.block_entities.get_mut(&idx) {
            if Arc::strong_count(&self.viewers) > 1 {
                self.changed_block_entities.insert(idx);
            }
            self.cached_init_packets.get_mut().clear();

            Some(be)
        } else {
            None
        }
    }

    fn set_block_entity(
        &mut self,
        x: u32,
        y: u32,
        z: u32,
        block_entity: Option<Compound>,
    ) -> Option<Compound> {
        check_block_oob(self, x, y, z);

        let idx = x + z * 16 + y * 16 * 16;

        match block_entity {
            Some(nbt) => {
                if Arc::strong_count(&self.viewers) > 1 {
                    self.changed_block_entities.insert(idx);
                }
                self.cached_init_packets.get_mut().clear();

                self.block_entities.insert(idx, nbt)
            }
            None => {
                let res = self.block_entities.remove(&idx);

                if res.is_some() {
                    self.cached_init_packets.get_mut().clear();
                }

                res
            }
        }
    }

    fn clear_block_entities(&mut self) {
        if self.block_entities.is_empty() {
            return;
        }

        self.cached_init_packets.get_mut().clear();

        if Arc::strong_count(&self.viewers) > 1 {
            self.changed_block_entities
                .extend(mem::take(&mut self.block_entities).into_keys());
        } else {
            self.block_entities.clear();
        }
    }

    fn biome(&self, x: u32, y: u32, z: u32) -> BiomeId {
        check_biome_oob(self, x, y, z);

        let idx = section_index::<16>(x, y, z);
        self.sections[y as usize / 16].biomes.get(idx)
    }

    fn set_biome(&mut self, x: u32, y: u32, z: u32, biome: BiomeId) -> BiomeId {
        check_biome_oob(self, x, y, z);

        let idx = section_index::<16>(x, y, z);
        let old_biome =
            self.sections[y as usize / 16]
                .biomes
                .set_with_global_bits(idx, biome, self.biome_bits);

        if biome != old_biome {
            self.cached_init_packets.get_mut().clear();

            if Arc::strong_count(&self.viewers) > 1 {
                self.changed_biomes = true;
            }
        }

        old_biome
    }

    fn fill_biome_section(&mut self, sect_y: u32, biome: BiomeId) {
        check_section_oob(self, sect_y);

        let sect = &mut self.sections[sect_y as usize];

        if let PalettedContainer::Single(b) = &sect.biomes {
            if *b != biome {
                self.cached_init_packets.get_mut().clear();
                self.changed_biomes = Arc::strong_count(&self.viewers) > 1;
            }
        } else {
            self.cached_init_packets.get_mut().clear();
            self.changed_biomes = Arc::strong_count(&self.viewers) > 1;
        }

        sect.biomes.fill(biome);
    }

    fn shrink_to_fit(&mut self) {
        // Compacted palettes may fit the packet limit even if the cached
        // encoding failed. Release the old buffer along with any error.
        *self.cached_init_packets.get_mut() = PacketBatch::default();

        for sect in &mut self.sections {
            sect.block_states.shrink_to_fit();
            sect.biomes.shrink_to_fit();
            sect.updates.shrink_to_fit();
        }
    }
}

#[cfg(test)]
mod tests {
    use chunkedge_generated::block::{PropName, PropValue};
    use chunkedge_nbt::compound;
    use chunkedge_protocol::CompressionThreshold;
    use chunkedge_registry::RegistryIdx;
    use chunkedge_registry::dimension_type::DimensionTypeId;

    use super::*;

    fn heightmap_idx(x: usize, z: usize) -> usize {
        z * 16 + x
    }

    fn decode_heightmap(data: &[i64], bits_per_entry: u32) -> [u32; 16 * 16] {
        let entries_per_long = i64::BITS / bits_per_entry;
        let mask = (1_u64 << bits_per_entry) - 1;
        let mut decoded = [0; 16 * 16];

        for (idx, value) in decoded.iter_mut().enumerate() {
            let long_idx = idx / entries_per_long as usize;
            let bit_offset = (idx % entries_per_long as usize) as u32 * bits_per_entry;
            *value = ((data[long_idx] as u64 >> bit_offset) & mask) as u32;
        }

        decoded
    }

    #[test]
    fn global_biome_width_is_independent_of_when_the_palette_grows() {
        // With 513 registered biomes, global IDs need ten bits even when
        // the highest ID currently in the section is only 256.
        let mut chunk = UnloadedChunk::with_height(16);
        for id in 1..=256 {
            chunk.sections[0].biomes.set(id, BiomeId::from_index(id));
        }
        let mut loaded = LoadedChunk::new(32, 513);
        loaded.insert(chunk);

        // Grow the second section after loading, then compare both encodings.
        for id in 1..=256 {
            loaded.set_biome(
                id % 16,
                16 + id / 256,
                id / 16 % 16,
                BiomeId::from_index(id as usize),
            );
        }
        let encode = |section: &Section| {
            let mut buf = vec![];
            section.biomes.encode_mc_format(&mut buf).unwrap();
            buf
        };
        let first = encode(&loaded.sections[0]);
        assert_eq!(first[0], 10);
        assert_eq!(first, encode(&loaded.sections[1]));

        let mut chunk = loaded.remove();
        chunk.set_biome(15, 15, 15, BiomeId::from_index(512));
        loaded.insert(chunk);
        assert_eq!(loaded.biome(0, 1, 0).to_index(), 256);
        assert_eq!(loaded.biome(15, 15, 15).to_index(), 512);
    }

    #[test]
    fn block_counts_include_waterlogged_blocks() {
        let mut section = Section::default();
        assert_eq!(section.block_counts(), (0, 0));
        section.block_states.fill(BlockState::WATER);
        assert_eq!(section.block_counts(), (4096, 4096));
        section.block_states.set(0, BlockState::AIR);
        section.block_states.set(1, BlockState::STONE);
        section.block_states.set(
            2,
            BlockState::OAK_SLAB.set(PropName::Waterlogged, PropValue::True),
        );
        assert_eq!(section.block_counts(), (4095, 4094));
    }

    #[test]
    fn filling_a_mixed_upper_section_uses_local_offsets() {
        let mut chunk = LoadedChunk::new(48, 200);
        chunk.set_block_state(3, 0, 7, BlockState::STONE);
        chunk.set_block_state(3, 16, 7, BlockState::STONE);
        chunk.set_block_state(3, 32, 7, BlockState::STONE);
        let _viewer = chunk.viewer_token();

        chunk.fill_block_state_section(1, BlockState::AIR);

        assert_eq!(chunk.block_state(3, 0, 7), BlockState::STONE);
        assert_eq!(chunk.block_state(3, 16, 7), BlockState::AIR);
        assert_eq!(chunk.block_state(3, 32, 7), BlockState::STONE);
        let updates = &chunk.sections[1].updates;
        assert_eq!(updates.len(), 1);
        let update = updates[0];
        assert_eq!((update.off_x(), update.off_y(), update.off_z()), (3, 0, 7));
    }

    #[test]
    fn loaded_chunk_unviewed_no_changes() {
        let mut chunk = LoadedChunk::new(512, 200);

        chunk.set_block(0, 10, 0, BlockState::MAGMA_BLOCK);
        chunk.assert_no_changes();

        chunk.set_biome(0, 0, 0, BiomeId::from_index(5));
        chunk.assert_no_changes();

        chunk.fill_block_states(BlockState::ACACIA_BUTTON);
        chunk.assert_no_changes();

        chunk.fill_biomes(BiomeId::from_index(42));
        chunk.assert_no_changes();
    }

    #[test]
    fn palette_compaction_retries_oversized_chunk_initialization() {
        use chunkedge_binary::BoundExceeded;
        use chunkedge_protocol::encode::PacketEncoder;

        let info = ChunkLayerInfo {
            dimension_type: DimensionTypeId::new(0),
            height: 4064,
            min_y: -2032,
            biome_registry_len: 2,
            threshold: CompressionThreshold(-1),
        };
        let mut chunk = LoadedChunk::new(info.height, info.biome_registry_len);

        // Grow the block palette into direct storage, then remove the extra
        // states. Each section still uses direct storage until compacted.
        let mut section = Section::default();
        for id in 1..=256 {
            section
                .block_states
                .set(id, BlockState::from_raw(id as u16).unwrap());
        }
        for i in 1..=256 {
            section.block_states.set(i, BlockState::AIR);
        }
        section.biomes.set(0, BiomeId::from_index(1));
        chunk.sections.fill(section);

        let encode = |chunk: &LoadedChunk| {
            let mut writer = PacketEncoder::new();
            chunk.write_init_packets(&mut writer, ChunkPos::default(), &info);
            writer.take()
        };
        let err = encode(&chunk).unwrap_err();
        let bound = err.0.downcast_ref::<BoundExceeded>().unwrap();
        assert_eq!(bound.limit, 2_097_152);
        assert!(bound.size > bound.limit);

        chunk.shrink_to_fit();
        assert!(!encode(&chunk).unwrap().is_empty());
    }

    #[test]
    fn loaded_chunk_changes_clear_packet_cache() {
        #[track_caller]
        fn check<T>(chunk: &mut LoadedChunk, change: impl FnOnce(&mut LoadedChunk) -> T) {
            let info = ChunkLayerInfo {
                dimension_type: DimensionTypeId::new(0),
                height: 512,
                min_y: -16,
                biome_registry_len: 200,
                threshold: CompressionThreshold(-1),
            };

            let mut buf = PacketBatch::default();
            let mut writer = PacketWriter::new(&mut buf, CompressionThreshold(-1));

            // Rebuild cache.
            chunk.write_init_packets(&mut writer, ChunkPos::new(3, 4), &info);

            // Check that the cache is built.
            assert!(!chunk.cached_init_packets.get_mut().is_empty());

            // Making a change should clear the cache.
            change(chunk);
            assert!(chunk.cached_init_packets.get_mut().is_empty());

            // Rebuild cache again.
            chunk.write_init_packets(&mut writer, ChunkPos::new(3, 4), &info);
            assert!(!chunk.cached_init_packets.get_mut().is_empty());
        }

        let mut chunk = LoadedChunk::new(512, 200);

        check(&mut chunk, |c| {
            c.set_block_state(0, 4, 0, BlockState::ACACIA_WOOD)
        });
        check(&mut chunk, |c| c.set_biome(1, 2, 3, BiomeId::from_index(4)));
        check(&mut chunk, |c| c.fill_biomes(BiomeId::DEFAULT));
        check(&mut chunk, |c| c.set_block_state(0, 4, 0, BlockState::AIR));
        // Filling a uniform section can still replace an indirect palette.
        check(&mut chunk, |c| {
            c.fill_block_state_section(0, BlockState::AIR)
        });
        check(&mut chunk, |c| c.fill_block_states(BlockState::WET_SPONGE));
        check(&mut chunk, |c| {
            c.set_block_entity(3, 40, 5, Some(compound! {}))
        });
        check(&mut chunk, |c| {
            c.block_entity_mut(3, 40, 5).unwrap();
        });
        check(&mut chunk, |c| c.set_block_entity(3, 40, 5, None));

        // Old block state is the same as new block state, so the cache should still be
        // intact.
        assert_eq!(
            chunk.set_block_state(0, 0, 0, BlockState::WET_SPONGE),
            BlockState::WET_SPONGE
        );

        assert!(!chunk.cached_init_packets.get_mut().is_empty());
    }

    #[test]
    fn heightmaps_handle_uniform_sections() {
        let mut chunk = LoadedChunk::new(64, 200);
        let empty = chunk.build_heightmaps();
        assert_eq!(empty.world_surface, [0; 256]);
        assert_eq!(empty.motion_blocking, [0; 256]);
        assert_eq!(empty.motion_blocking_no_leaves, [0; 256]);

        chunk.fill_block_state_section(0, BlockState::STONE);
        chunk.fill_block_state_section(2, BlockState::OAK_LEAVES);
        chunk.set_block_state(3, 48, 7, BlockState::STONE);

        let maps = chunk.build_heightmaps();
        let mut expected = [48; 256];
        expected[heightmap_idx(3, 7)] = 49;
        assert_eq!(maps.world_surface, expected);
        assert_eq!(maps.motion_blocking, expected);
        let mut expected = [16; 256];
        expected[heightmap_idx(3, 7)] = 49;
        assert_eq!(maps.motion_blocking_no_leaves, expected);
    }

    #[test]
    fn heightmaps_resolve_independently_across_sections() {
        let mut chunk = LoadedChunk::new(64, 200);
        chunk.set_block_state(3, 48, 7, BlockState::DANDELION);
        chunk.set_block_state(3, 47, 7, BlockState::OAK_LEAVES);
        chunk.set_block_state(3, 0, 7, BlockState::WATER);
        chunk.set_block_state(7, 31, 3, BlockState::OAK_LEAVES);

        let maps = chunk.build_heightmaps();
        let column = heightmap_idx(3, 7);
        assert_eq!(maps.world_surface[column], 49);
        assert_eq!(maps.motion_blocking[column], 48);
        assert_eq!(maps.motion_blocking_no_leaves[column], 1);
        let leaves = heightmap_idx(7, 3);
        assert_eq!(maps.world_surface[leaves], 32);
        assert_eq!(maps.motion_blocking[leaves], 32);
        assert_eq!(maps.motion_blocking_no_leaves[leaves], 0);
    }

    #[test]
    fn encode_heightmap_uses_dynamic_bit_width() {
        let mut chunk = LoadedChunk::new(512, 200);
        chunk.set_block_state(0, 511, 0, BlockState::STONE);

        let motion_blocking = chunk.build_heightmaps().motion_blocking;
        assert_eq!(motion_blocking[heightmap_idx(0, 0)], 512);

        let encoded = LoadedChunk::encode_heightmap(&motion_blocking, chunk.height());
        // 512 world height => ceil(log2(512 + 1)) = 10 bits, so 64/10 = 6 entries per
        // long.
        assert_eq!(encoded.len(), 43);

        let decoded = decode_heightmap(&encoded, 10);
        assert_eq!(decoded[heightmap_idx(0, 0)], 512);
        assert_eq!(decoded[heightmap_idx(1, 0)], 0);
    }
}
