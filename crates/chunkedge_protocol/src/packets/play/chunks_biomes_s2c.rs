use std::borrow::Cow;

use chunkedge_binary::{Bounded, Decode, Encode};

use crate::{ChunkPos, Packet};

#[derive(Clone, Debug, Encode, Decode, Packet)]
pub struct ChunksBiomesS2c<'a> {
    pub chunks: Cow<'a, [ChunkBiome<'a>]>,
}

#[derive(Clone, Debug, Encode, Decode)]
pub struct ChunkBiome<'a> {
    #[packet(with = crate::chunk_pos::packed)]
    pub pos: ChunkPos,
    /// Chunk data structure, with sections containing only the `Biomes` field.
    pub data: Bounded<&'a [u8], 2097152>,
}

impl<'a> ChunksBiomesS2c<'a> {
    /// Split at chunk boundaries, including the packet ID, list count, packed
    /// positions and byte array lengths in the frame budget.
    pub fn write_batched<W: crate::encode::WritePacket>(
        writer: &mut W,
        mut chunks: &'a [ChunkBiome<'a>],
    ) {
        use chunkedge_binary::VarInt;

        while !chunks.is_empty() {
            let mut size = VarInt(Self::ID).written_size();
            let mut count = 0;
            for chunk in chunks {
                let len = chunk.data.len();
                size += 8 + VarInt(len as i32).written_size() + len;
                if count > 0
                    && size + VarInt(count + 1).written_size() > crate::MAX_PACKET_SIZE as usize
                {
                    break;
                }
                count += 1;
            }
            let (batch, rest) = chunks.split_at(count as usize);
            Self::write_batch(writer, batch);
            chunks = rest;
        }
    }

    fn write_batch<W: crate::encode::WritePacket>(writer: &mut W, chunks: &'a [ChunkBiome<'a>]) {
        let packet = Self {
            chunks: Cow::Borrowed(chunks),
        };
        if chunks.len() == 1 {
            writer.write_packet(&packet);
        } else if writer.write_packet_fallible(&packet).is_err() {
            // Compression can expand incompressible data. The encoder rolls
            // back a failed frame, so retry smaller batches in order.
            let (left, right) = chunks.split_at(chunks.len() / 2);
            Self::write_batch(writer, left);
            Self::write_batch(writer, right);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MAX_PACKET_SIZE, PacketDecoder, PacketEncoder, VarInt};

    #[test]
    fn exact_frame_limit_includes_count_and_chunk_headers() {
        let headers = VarInt(ChunksBiomesS2c::ID).written_size() + 2 + 127 * 9 + 8 + 3;
        let data = vec![0; MAX_PACKET_SIZE as usize - headers];
        let mut chunks = vec![
            ChunkBiome {
                pos: ChunkPos::new(0, 0),
                data: (&[][..]).into()
            };
            129
        ];
        chunks[0].data = data.as_slice().into();
        let mut encoder = PacketEncoder::new();
        ChunksBiomesS2c::write_batched(&mut encoder, &chunks);
        let mut decoder = PacketDecoder::new();
        decoder.queue_slice(&encoder.take().unwrap());
        for expected in [128, 1] {
            let frame = decoder.try_next_packet().unwrap().unwrap();
            assert_eq!(
                frame.decode::<ChunksBiomesS2c>().unwrap().chunks.len(),
                expected
            );
        }
        assert!(decoder.try_next_packet().unwrap().is_none());
    }
}
