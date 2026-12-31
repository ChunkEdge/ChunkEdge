use std::borrow::Cow;

use chunkedge_binary::{Bounded, Decode, Encode};

use crate::encode::{PacketTooLarge, WritePacket};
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
    /// Group chunks by payload size and let the encoder check the final frame.
    pub fn write_batched<W: WritePacket>(writer: &mut W, mut chunks: &'a [ChunkBiome<'a>]) {
        if chunks.is_empty() {
            return;
        }
        writer.with_writer(|writer| {
            let budget = writer.batch_budget();
            while !chunks.is_empty() {
                let mut size = 0;
                let count = chunks
                    .iter()
                    .take_while(|chunk| {
                        size += chunk.data.len();
                        size <= budget
                    })
                    .count();
                let (batch, rest) = chunks.split_at(count.max(1));
                if let Err(err) = Self::write_batch(writer, batch) {
                    writer.write_packet_batch(Err(err.context(Self::NAME).into()));
                    return;
                }
                chunks = rest;
            }
        });
    }

    fn write_batch(
        writer: &mut impl WritePacket,
        chunks: &'a [ChunkBiome<'a>],
    ) -> anyhow::Result<()> {
        let packet = Self {
            chunks: Cow::Borrowed(chunks),
        };
        match writer.write_packet_fallible(&packet) {
            Err(err) if err.is::<PacketTooLarge>() && chunks.len() > 1 => {
                // The encoder rolled back this frame. Retry the halves in order.
                let (left, right) = chunks.split_at(chunks.len() / 2);
                Self::write_batch(writer, left)?;
                Self::write_batch(writer, right)
            }
            result => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MAX_PACKET_SIZE, PacketDecoder, PacketEncoder};

    fn chunk(x: i32, data: &[u8]) -> ChunkBiome<'_> {
        ChunkBiome {
            pos: ChunkPos::new(x, 0),
            data: data.into(),
        }
    }

    #[test]
    fn framing_overhead_splits_a_full_payload_in_order() {
        let data = vec![0; MAX_PACKET_SIZE as usize / 2];
        let chunks = [chunk(1, &data), chunk(2, &data)];
        let mut encoder = PacketEncoder::new();
        ChunksBiomesS2c::write_batched(&mut encoder, &chunks);
        let mut decoder = PacketDecoder::new();
        decoder.queue_slice(&encoder.take().unwrap());
        for expected in chunks {
            let frame = decoder.try_next_packet().unwrap().unwrap();
            let packet = frame.decode::<ChunksBiomesS2c>().unwrap();
            assert_eq!(packet.chunks.len(), 1);
            assert_eq!(packet.chunks[0].pos, expected.pos);
        }
        assert!(decoder.try_next_packet().unwrap().is_none());
    }

    #[cfg(feature = "compression")]
    #[test]
    fn compressible_payloads_can_share_one_large_frame() {
        let data = vec![0; 1024 * 1024];
        let chunks = [chunk(1, &data), chunk(2, &data)];
        let threshold = crate::CompressionThreshold(1);
        let mut encoder = PacketEncoder::new();
        encoder.set_compression(threshold);
        ChunksBiomesS2c::write_batched(&mut encoder, &chunks);
        let mut decoder = PacketDecoder::new();
        decoder.set_compression(threshold);
        decoder.queue_slice(&encoder.take().unwrap());
        let frame = decoder.try_next_packet().unwrap().unwrap();
        assert_eq!(frame.decode::<ChunksBiomesS2c>().unwrap().chunks.len(), 2);
        assert!(decoder.try_next_packet().unwrap().is_none());
    }

    #[test]
    fn invalid_fields_are_not_retried_as_smaller_batches() {
        let data = vec![0; 2_097_153];
        let chunks = [chunk(1, &[]), chunk(2, &data)];
        let mut encoder = PacketEncoder::new();
        let err = ChunksBiomesS2c::write_batch(&mut encoder, &chunks).unwrap_err();
        assert!(err.is::<chunkedge_binary::BoundExceeded>());
        assert!(encoder.take().unwrap().is_empty());
        ChunksBiomesS2c::write_batched(&mut encoder, &chunks);
        assert!(
            encoder
                .take()
                .unwrap_err()
                .0
                .is::<chunkedge_binary::BoundExceeded>()
        );
    }
}
