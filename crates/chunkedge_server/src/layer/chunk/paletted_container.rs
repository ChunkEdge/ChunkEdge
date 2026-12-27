use std::hash::Hash;
use std::io::Write;

use arrayvec::ArrayVec;
use chunkedge_binary::Encode;
use chunkedge_protocol::{BlockState, VarInt};
use chunkedge_registry::RegistryIdx;
use chunkedge_registry::biome::BiomeId;
use indexmap::IndexSet;
use rustc_hash::{FxBuildHasher, FxHashSet};

use super::chunk::bit_width;

const MAX_LINEAR_BITS: usize = 4;
const MAX_LOCAL_BITS: usize = 8;

/// Block states and biomes use the same palette layout, but start at different widths.
pub(super) trait PaletteEntry: Copy + Eq + Hash + Default {
    const MIN_BITS: usize;
    const GLOBAL_BITS: usize;

    fn id(self) -> usize;
    fn from_id(id: usize) -> Self;
}

impl PaletteEntry for BlockState {
    const MIN_BITS: usize = 4;
    const GLOBAL_BITS: usize = bit_width(BlockState::max_raw() as usize);

    fn id(self) -> usize {
        self.to_raw() as usize
    }

    fn from_id(id: usize) -> Self {
        Self::from_raw(id as u16).unwrap()
    }
}

impl PaletteEntry for BiomeId {
    const MIN_BITS: usize = 1;
    // Unloaded chunks have no registry. Keep the full ID until the chunk is loaded.
    const GLOBAL_BITS: usize = u32::BITS as usize;

    fn id(self) -> usize {
        self.to_index()
    }

    fn from_id(id: usize) -> Self {
        Self::from_index(id)
    }
}

/// A section starts with a single value. As the palette grows, each position
/// stores a local index of up to eight bits. Beyond that it stores a registry ID.
#[derive(Clone, Debug)]
pub(super) enum PalettedContainer<T, const LEN: usize> {
    Single(T),
    Indirect(Box<Indirect<T>>),
    Direct(Box<BitStorage>),
}

#[derive(Clone, Debug)]
pub(super) struct Indirect<T> {
    palette: Palette<T>,
    indices: BitStorage,
}

/// Small palettes are cheap to scan. Larger ones use a hash table to look up
/// indices while keeping entries in the order they were added.
#[derive(Clone, Debug)]
enum Palette<T> {
    Linear(ArrayVec<T, { 1 << MAX_LINEAR_BITS }>),
    Hash(IndexSet<T, FxBuildHasher>),
}

impl<T: PaletteEntry> Palette<T> {
    fn get(&self, index: usize) -> T {
        match self {
            Self::Linear(values) => values[index],
            Self::Hash(values) => values[index],
        }
    }

    fn index(&self, value: T) -> Option<usize> {
        match self {
            Self::Linear(values) => values.iter().position(|&v| v == value),
            Self::Hash(values) => values.get_index_of(&value),
        }
    }

    fn push(&mut self, value: T) -> usize {
        match self {
            Self::Linear(values) => {
                values.push(value);
                values.len() - 1
            }
            Self::Hash(values) => values.insert_full(value).0,
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Linear(values) => values.len(),
            Self::Hash(values) => values.len(),
        }
    }
}

/// Minecraft packs entries from the low bits up. Each entry fits entirely
/// in one word. Unused bits at the top of a word stay zero.
#[derive(Clone, Debug)]
pub(super) struct BitStorage {
    bits: usize,
    per_word: usize,
    mask: u64,
    words: Box<[u64]>,
}

impl BitStorage {
    fn new(len: usize, bits: usize) -> Self {
        let per_word = 64 / bits;
        Self {
            bits,
            per_word,
            mask: (1 << bits) - 1,
            words: vec![0; len.div_ceil(per_word)].into_boxed_slice(),
        }
    }

    fn get(&self, index: usize) -> usize {
        let shift = index % self.per_word * self.bits;
        ((self.words[index / self.per_word] >> shift) & self.mask) as usize
    }

    fn set(&mut self, index: usize, value: usize) {
        assert!(
            value as u64 <= self.mask,
            "value does not fit in packed storage"
        );
        let word = &mut self.words[index / self.per_word];
        let shift = index % self.per_word * self.bits;
        *word = (*word & !(self.mask << shift)) | ((value as u64) << shift);
    }
}

impl<T: PaletteEntry, const LEN: usize> Default for PalettedContainer<T, LEN> {
    fn default() -> Self {
        Self::Single(T::default())
    }
}

impl<T: PaletteEntry, const LEN: usize> PalettedContainer<T, LEN> {
    pub(super) fn fill(&mut self, value: T) {
        *self = Self::Single(value);
    }

    pub(super) fn get(&self, index: usize) -> T {
        debug_assert!(index < LEN);
        match self {
            Self::Single(value) => *value,
            Self::Indirect(local) => local.palette.get(local.indices.get(index)),
            Self::Direct(ids) => T::from_id(ids.get(index)),
        }
    }

    pub(super) fn set(&mut self, index: usize, value: T) -> T {
        self.set_with_global_bits(index, value, T::GLOBAL_BITS)
    }

    /// The layer supplies the registry width for biomes. Only direct storage
    /// uses this width, including after edits reduce the number of distinct IDs.
    pub(super) fn set_with_global_bits(&mut self, index: usize, value: T, global_bits: usize) -> T {
        let old = self.get(index);
        if old == value {
            return old;
        }

        match self {
            Self::Single(_) => {
                let mut indices = BitStorage::new(LEN, T::MIN_BITS);
                indices.set(index, 1);
                *self = Self::Indirect(Box::new(Indirect {
                    palette: Palette::Linear(ArrayVec::from_iter([old, value])),
                    indices,
                }));
            }
            Self::Indirect(local) => {
                if let Some(id) = local.palette.index(value) {
                    local.indices.set(index, id);
                } else if local.palette.len() < 1 << local.indices.bits {
                    local.indices.set(index, local.palette.push(value));
                } else {
                    let bits = local.indices.bits;
                    *self = if bits == MAX_LOCAL_BITS {
                        self.to_direct(global_bits)
                    } else {
                        self.rebuild_local(bits + 1)
                    };
                    return self.set_with_global_bits(index, value, global_bits);
                }
            }
            Self::Direct(ids) => ids.set(index, value.id()),
        }
        old
    }

    fn to_direct(&self, bits: usize) -> Self {
        assert!(bits > MAX_LOCAL_BITS, "too many entries for the registry");
        let mut ids = BitStorage::new(LEN, bits);
        for i in 0..LEN {
            ids.set(i, self.get(i).id());
        }
        Self::Direct(Box::new(ids))
    }

    /// Assign new indices in section order, as vanilla does on resize.
    fn rebuild_local(&self, bits: usize) -> Self {
        let mut palette = if bits <= MAX_LINEAR_BITS {
            Palette::Linear(ArrayVec::new())
        } else {
            Palette::Hash(IndexSet::with_capacity_and_hasher(1 << bits, FxBuildHasher))
        };
        let mut indices = BitStorage::new(LEN, bits);
        if let Self::Indirect(old) = self {
            // Each old index identifies a unique value. Assign its new index
            // on first use so repeated values need no palette lookup.
            let mut remap = [None; 1 << MAX_LOCAL_BITS];
            for i in 0..LEN {
                let old_id = old.indices.get(i);
                let new_id =
                    remap[old_id].get_or_insert_with(|| palette.push(old.palette.get(old_id)));
                indices.set(i, *new_id);
            }
        } else {
            for i in 0..LEN {
                let value = self.get(i);
                let id = palette.index(value).unwrap_or_else(|| palette.push(value));
                indices.set(i, id);
            }
        }
        Self::Indirect(Box::new(Indirect { palette, indices }))
    }

    /// Reclaim unused palette entries after edits. Count first so we only
    /// repack the section once, even when it shrinks by several bits.
    pub(super) fn shrink_to_fit(&mut self) {
        if matches!(self, Self::Single(_)) {
            return;
        }
        let mut used = FxHashSet::default();
        for i in 0..LEN {
            used.insert(self.get(i));
            if used.len() > 1 << MAX_LOCAL_BITS {
                return;
            }
        }
        if used.len() == 1 {
            self.fill(self.get(0));
        } else {
            let bits = T::MIN_BITS.max(bit_width(used.len() - 1));
            if let Self::Indirect(local) = self
                && local.indices.bits == bits
                && local.palette.len() == used.len()
            {
                return;
            }
            *self = self.rebuild_local(bits);
        }
    }

    /// Write the width, the palette (if any), and the packed words.
    /// The client knows the word count from the section size and width.
    pub(super) fn encode_mc_format(&self, mut writer: impl Write) -> anyhow::Result<()> {
        let storage = match self {
            Self::Single(value) => {
                0_u8.encode(&mut writer)?;
                return VarInt(value.id() as i32).encode(writer);
            }
            Self::Indirect(local) => {
                (local.indices.bits as u8).encode(&mut writer)?;
                VarInt(local.palette.len() as i32).encode(&mut writer)?;
                for i in 0..local.palette.len() {
                    VarInt(local.palette.get(i).id() as i32).encode(&mut writer)?;
                }
                &local.indices
            }
            Self::Direct(ids) => {
                (ids.bits as u8).encode(&mut writer)?;
                ids.as_ref()
            }
        };
        for word in &storage.words {
            word.encode(&mut writer)?;
        }
        Ok(())
    }
}

impl<const LEN: usize> PalettedContainer<BiomeId, LEN> {
    /// A section built before loading uses full biome IDs. Pack them to
    /// the server's registry width once, when the chunk enters a layer.
    pub(super) fn pack_global_ids(&mut self, bits: usize) {
        if let Self::Direct(ids) = self
            && ids.bits != bits
        {
            *self = self.to_direct(bits);
        }
    }
}

#[cfg(test)]
mod tests {
    use chunkedge_binary::Decode;
    use rand::rngs::StdRng;
    use rand::{RngExt, SeedableRng};

    use super::*;
    use crate::layer::chunk::chunk::{BiomeContainer, BlockStateContainer};

    fn encoded<T: PaletteEntry, const LEN: usize>(
        container: &PalettedContainer<T, LEN>,
    ) -> Vec<u8> {
        let mut bytes = vec![];
        container.encode_mc_format(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn biome_palette_spans_a_full_section() {
        let mut section = BiomeContainer::default();
        assert_eq!(encoded(&section), [0, 0]);
        section.set(4095, BiomeId::from_index(1));
        let buf = encoded(&section);
        assert_eq!(&buf[..4], &[1, 2, 0, 1]);
        assert_eq!(buf.len(), 4 + 64 * 8);
        assert_eq!(&buf[buf.len() - 8..], &(1_u64 << 63).to_be_bytes());
    }

    #[test]
    fn palette_growth_preserves_packed_values() {
        fn check<T: PaletteEntry>(min_bits: usize, global_bits: usize) {
            let mut section = PalettedContainer::<T, 4096>::default();
            // Sparse registry IDs make local indices distinguishable from global IDs.
            for index in 1_usize..=256 {
                section.set_with_global_bits(index, T::from_id(index * 2), global_bits);
                if !index.is_power_of_two() && index != 255 {
                    continue;
                }

                let buf = encoded(&section);
                let mut input = buf.as_slice();
                let bits = u8::decode(&mut input).unwrap() as usize;
                if index < 256 {
                    assert_eq!(bits, min_bits.max(bit_width(index)));
                    assert_eq!(VarInt::decode(&mut input).unwrap().0 as usize, index + 1);
                    for entry in 0..=index {
                        assert_eq!(VarInt::decode(&mut input).unwrap().0 as usize, entry * 2);
                    }
                } else {
                    assert_eq!(bits, global_bits);
                }

                // Check the wire data independently, including padding between words.
                for start in (0..4096).step_by(64 / bits) {
                    let mut word = u64::decode(&mut input).unwrap();
                    for i in start..start + 64 / bits {
                        let expected = if i > index {
                            0
                        } else if index < 256 {
                            i
                        } else {
                            i * 2
                        };
                        assert_eq!(word & ((1 << bits) - 1), expected as u64);
                        word >>= bits;
                    }
                    assert_eq!(word, 0);
                }
                assert!(input.is_empty());
            }
        }

        check::<BlockState>(4, bit_width(BlockState::max_raw().into()));
        check::<BiomeId>(1, 10);
    }

    #[test]
    fn growth_preserves_values_and_drops_unused_entries() {
        let mut section = BiomeContainer::default();
        for (i, id) in [(3, 10), (1, 20), (2, 30), (0, 20), (2, 10)] {
            section.set(i, BiomeId::from_index(id));
        }
        // Adding a fifth value grows the palette. The first four positions
        // now use only 20 and 10, and the rest of the section still uses 0.
        section.set(5, BiomeId::from_index(40));
        let PalettedContainer::Indirect(local) = &section else {
            panic!("expected local palette")
        };
        assert_eq!(local.palette.len(), 4);
        assert!(local.palette.index(BiomeId::from_index(30)).is_none());
        for (i, id) in [20, 20, 10, 10, 0, 40].into_iter().enumerate() {
            assert_eq!(section.get(i).to_index(), id);
        }
    }

    #[test]
    fn shrink_global_to_local_and_single() {
        let mut section = BlockStateContainer::default();
        for id in 1..=256 {
            section.set(id, BlockState::from_id(id));
        }
        section.shrink_to_fit();
        assert!(matches!(section, PalettedContainer::Direct(_)));
        for i in 1..256 {
            section.set(i, BlockState::AIR);
        }
        section.shrink_to_fit();
        assert_eq!(encoded(&section)[0], 4);
        assert_eq!(section.get(256).id(), 256);
        section.set(256, BlockState::AIR);
        section.shrink_to_fit();
        assert_eq!(encoded(&section), [0, 0]);
    }

    #[test]
    fn random_assignments() {
        let mut rng = StdRng::seed_from_u64(42);
        let mut section = PalettedContainer::<BiomeId, 100>::default();
        for range in [4, 16, 64, 512] {
            let init = BiomeId::from_index(rng.random_range(0..range));
            section.fill(init);
            let mut expected = [init; 100];
            for i in 0..1000 {
                let idx = rng.random_range(0..100);
                let value = BiomeId::from_index(rng.random_range(0..range));
                assert_eq!(section.set(idx, value), expected[idx]);
                expected[idx] = value;
                if i % 100 == 0 {
                    section.shrink_to_fit();
                }
                for (j, &entry) in expected.iter().enumerate() {
                    assert_eq!(section.get(j), entry);
                }
            }
        }
    }
}
