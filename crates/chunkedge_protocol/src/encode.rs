#[cfg(feature = "encryption")]
use aes::cipher::KeyIvInit;
use anyhow::ensure;
use bytes::{BufMut, BytesMut};
use chunkedge_binary::{Encode, VarInt};
use std::sync::Arc;
use tracing::warn;

#[cfg(feature = "compression")]
use crate::MAX_UNCOMPRESSED_SIZE;
use crate::{CompressionThreshold, MAX_PACKET_SIZE, Packet};

/// A packet exceeded a protocol size limit.
#[derive(Copy, Clone, Debug, thiserror::Error)]
#[error("{packet} exceeds the limit of {limit} {unit} (got {size})")]
pub struct PacketTooLarge {
    pub packet: &'static str,
    pub unit: &'static str,
    pub size: usize,
    pub limit: usize,
}

fn check_size(packet: &'static str, size: usize, limit: usize) -> anyhow::Result<()> {
    ensure!(
        size <= limit,
        PacketTooLarge {
            packet,
            unit: "packet bytes",
            size,
            limit
        }
    );
    Ok(())
}

/// The AES block cipher with a 128 bit key, using the CFB-8 mode of
/// operation.
#[cfg(feature = "encryption")]
type Cipher = cfb8::Encryptor<aes::Aes128>;

/// An encoding failure shared by all recipients of a packet batch.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{0:#}")]
pub struct PacketEncodeError(pub Arc<anyhow::Error>);

impl From<anyhow::Error> for PacketEncodeError {
    fn from(error: anyhow::Error) -> Self {
        Self(Arc::new(error))
    }
}

/// A sequence of framed packets. An unhandled encoding error invalidates the
/// whole sequence, including any cached or broadcast copies.
#[derive(Debug, Default, Clone)]
pub struct PacketBatch {
    buf: BytesMut,
    error: Option<PacketEncodeError>,
}

pub type PacketBytes<'a> = Result<&'a [u8], PacketEncodeError>;

impl PacketBatch {
    fn record_error<P: Packet>(&mut self, err: anyhow::Error) {
        warn!("Failed to write packet '{}': {err:#}", P::NAME);
        self.error
            .get_or_insert_with(|| err.context(P::NAME).into());
    }

    pub fn as_bytes(&self) -> PacketBytes<'_> {
        match &self.error {
            Some(err) => Err(err.clone()),
            None => Ok(&self.buf),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty() && self.error.is_none()
    }

    pub fn clear(&mut self) {
        self.buf.clear();
        self.error = None;
    }

    pub fn shrink_to_fit(&mut self) {
        if self.buf.capacity() > self.buf.len() {
            self.buf = BytesMut::from(self.buf.as_ref());
        }
    }
}

#[derive(Default)]
pub struct PacketEncoder {
    batch: PacketBatch,
    threshold: CompressionThreshold,
    #[cfg(feature = "compression")]
    compress_buf: Vec<u8>,
    #[cfg(feature = "encryption")]
    cipher: Option<Cipher>,
}

impl PacketEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn append_bytes(&mut self, bytes: &[u8]) {
        self.batch.buf.extend_from_slice(bytes)
    }

    /// Writes a frame before all queued packets. Like [`WritePacket::write_packet`],
    /// an encoding failure invalidates the entire batch.
    pub fn write_packet_front<P: Packet + Encode>(&mut self, pkt: &P) {
        if let Err(err) = self.prepend_packet(pkt) {
            self.batch.record_error::<P>(err);
        }
    }

    /// Prepends a complete frame. On failure the previous contents are preserved.
    pub fn prepend_packet<P: Packet + Encode>(&mut self, pkt: &P) -> anyhow::Result<()> {
        let start = self.batch.buf.len();
        self.append_packet(pkt)?;
        self.batch.buf.rotate_left(start);
        Ok(())
    }

    /// Appends a complete frame. On failure the previous contents are preserved.
    pub fn append_packet<P: Packet + Encode>(&mut self, pkt: &P) -> anyhow::Result<()> {
        self.write_packet_fallible(pkt)
    }

    /// Frames a packet ID and an already encoded body using the current
    /// compression settings. On failure the previous contents are preserved.
    pub fn append_raw_packet(&mut self, id: i32, body: &[u8]) -> anyhow::Result<()> {
        self.with_writer(|writer| {
            writer.append_frame("raw packet", |buf| {
                VarInt(id).encode((&mut *buf).writer())?;
                buf.extend_from_slice(body);
                Ok(())
            })
        })
    }

    /// Takes and optionally encrypts the buffered frames. Failed batches
    /// stay invalid until explicitly cleared.
    pub fn take(&mut self) -> Result<BytesMut, PacketEncodeError> {
        self.batch.as_bytes()?;
        #[cfg(feature = "encryption")]
        if let Some(cipher) = &mut self.cipher {
            cipher.encrypt(&mut self.batch.buf);
        }

        Ok(self.batch.buf.split())
    }

    pub fn clear(&mut self) {
        self.batch.clear();
    }

    #[cfg(feature = "compression")]
    pub fn set_compression(&mut self, threshold: CompressionThreshold) {
        self.threshold = threshold;
    }

    /// Initializes the cipher with the given key and IV. All future packets **and any
    /// that have not been [taken] yet** are encrypted.
    ///
    /// [taken]: Self::take
    ///
    /// # Panics
    ///
    /// Panics if encryption is already enabled.
    #[cfg(feature = "encryption")]
    pub fn enable_encryption(&mut self, key: &[u8; 16], iv: &[u8; 16]) {
        assert!(self.cipher.is_none(), "encryption is already enabled");
        self.cipher = Some(Cipher::new_from_slices(key, iv).expect("invalid key"));
    }
}

/// Types that can have packets written to them.
pub trait WritePacket {
    fn with_writer<R>(&mut self, f: impl FnOnce(&mut PacketWriter<'_>) -> R) -> R;

    /// Any encoding failure invalidates the batch for every recipient.
    fn write_packet<P: Packet + Encode>(&mut self, packet: &P) {
        self.with_writer(|writer| {
            if let Err(err) = writer.append(packet) {
                writer.batch.record_error::<P>(err);
            }
        });
    }

    /// On failure the caller can recover without invalidating the batch.
    fn write_packet_fallible<P: Packet + Encode>(&mut self, packet: &P) -> anyhow::Result<()> {
        self.with_writer(|writer| writer.append(packet))
    }

    /// Copies complete frames or propagates their failure.
    fn write_packet_batch(&mut self, packets: PacketBytes<'_>) {
        self.with_writer(|writer| match packets {
            Ok(bytes) => writer.batch.buf.extend_from_slice(bytes),
            Err(err) => {
                writer.batch.error.get_or_insert(err);
            }
        });
    }

    fn write_packet_bytes(&mut self, bytes: &[u8]) {
        self.write_packet_batch(Ok(bytes));
    }
}

impl<W: WritePacket> WritePacket for &mut W {
    fn with_writer<R>(&mut self, f: impl FnOnce(&mut PacketWriter<'_>) -> R) -> R {
        (**self).with_writer(f)
    }
}

impl<T: WritePacket> WritePacket for bevy_ecs::world::Mut<'_, T> {
    fn with_writer<R>(&mut self, f: impl FnOnce(&mut PacketWriter<'_>) -> R) -> R {
        self.as_mut().with_writer(f)
    }
}

impl WritePacket for PacketEncoder {
    fn with_writer<R>(&mut self, f: impl FnOnce(&mut PacketWriter<'_>) -> R) -> R {
        f(&mut PacketWriter {
            batch: &mut self.batch,
            threshold: self.threshold,
            #[cfg(feature = "compression")]
            scratch: Some(&mut self.compress_buf),
        })
    }
}

#[derive(Debug)]
pub struct PacketWriter<'a> {
    batch: &'a mut PacketBatch,
    threshold: CompressionThreshold,
    #[cfg(feature = "compression")]
    scratch: Option<&'a mut Vec<u8>>,
}

impl WritePacket for PacketWriter<'_> {
    fn with_writer<R>(&mut self, f: impl FnOnce(&mut PacketWriter<'_>) -> R) -> R {
        f(self)
    }
}

impl<'a> PacketWriter<'a> {
    pub fn new(batch: &'a mut PacketBatch, threshold: CompressionThreshold) -> Self {
        #[cfg(not(feature = "compression"))]
        assert!(threshold.0 < 0, "compression feature must be enabled");
        Self {
            batch,
            threshold,
            #[cfg(feature = "compression")]
            scratch: None,
        }
    }

    /// Approximate payload budget for batching. Framing and compression determine
    /// whether the encoded packet actually fits.
    pub(crate) fn batch_budget(&self) -> usize {
        #[cfg(feature = "compression")]
        if self.threshold.0 >= 0 {
            return MAX_UNCOMPRESSED_SIZE;
        }
        MAX_PACKET_SIZE as usize
    }

    /// Append directly to shared staging storage. An unhandled failure belongs
    /// only to this broadcast, so discard its bytes and return the error separately.
    pub fn stage<R, F: FnOnce(&mut PacketWriter) -> R>(
        buf: &mut BytesMut,
        threshold: CompressionThreshold,
        f: F,
    ) -> (R, Option<PacketEncodeError>) {
        let start = buf.len();
        let mut batch = PacketBatch {
            buf: std::mem::take(buf),
            error: None,
        };
        let result = f(&mut PacketWriter::new(&mut batch, threshold));
        *buf = batch.buf;
        if batch.error.is_some() {
            buf.truncate(start);
        }
        (result, batch.error)
    }

    fn append<P: Packet + Encode>(&mut self, pkt: &P) -> anyhow::Result<()> {
        self.append_frame(P::NAME, |buf| pkt.encode_with_id(buf.writer()))
    }

    fn append_frame(
        &mut self,
        name: &'static str,
        encode: impl FnOnce(&mut BytesMut) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let start = self.batch.buf.len();
        let result = encode(&mut self.batch.buf).and_then(|()| self.finish_frame(name, start));
        if result.is_err() {
            self.batch.buf.truncate(start);
        }
        result
    }

    fn finish_frame(&mut self, name: &'static str, start: usize) -> anyhow::Result<()> {
        let buf = &mut self.batch.buf;
        let len = buf.len() - start;
        let compression = self.threshold.0 >= 0;

        #[cfg(feature = "compression")]
        if compression && len >= self.threshold.0 as usize {
            use flate2::{Compression, bufread::ZlibEncoder};
            use std::io::Read;

            check_size(name, len, MAX_UNCOMPRESSED_SIZE)?;
            let mut tmp = Vec::new();
            let scratch = self.scratch.as_deref_mut().unwrap_or(&mut tmp);
            scratch.clear();
            let mut z = ZlibEncoder::new(&buf[start..], Compression::new(4));
            let size = VarInt(len as i32);
            let packet_len = size.written_size() + z.read_to_end(scratch)?;
            check_size(name, packet_len, MAX_PACKET_SIZE as usize)?;

            buf.truncate(start);
            let mut writer = (&mut *buf).writer();
            VarInt(packet_len as i32).encode(&mut writer)?;
            size.encode(&mut writer)?;
            buf.extend_from_slice(scratch);
            return Ok(());
        }

        // Below the compression threshold the extra data length is zero.
        let extra = usize::from(compression);
        check_size(name, len + extra, MAX_PACKET_SIZE as usize)?;
        let size = VarInt((len + extra) as i32);
        let prefix = size.written_size() + extra;
        buf.put_bytes(0, prefix);
        buf.copy_within(start..start + len, start + prefix);
        let mut front = &mut buf[start..];
        size.encode(&mut front)?;
        if compression {
            VarInt(0).encode(front)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packets::login::HelloC2s;
    use crate::packets::play::{KeepAliveS2c, SetEntityDataS2c};
    use chunkedge_binary::{Bounded, RawBytes};

    fn assert_oversized_rollback(data: &[u8], threshold: CompressionThreshold, limit: usize) {
        let packet = SetEntityDataS2c {
            entity_id: VarInt(1),
            tracked_values: RawBytes(data),
        };
        let valid = KeepAliveS2c { id: 123 };
        let mut enc = PacketEncoder::new();
        #[cfg(feature = "compression")]
        enc.set_compression(threshold);
        enc.append_packet(&valid).unwrap();
        let original = enc.batch.buf.clone();
        let mut buf = enc.batch.clone();
        let mut writer = PacketWriter::new(&mut buf, threshold);
        for err in [
            enc.append_packet(&packet).unwrap_err(),
            enc.prepend_packet(&packet).unwrap_err(),
            writer.write_packet_fallible(&packet).unwrap_err(),
        ] {
            let size = err.downcast::<PacketTooLarge>().unwrap();
            assert_eq!(size.packet, SetEntityDataS2c::NAME);
            assert_eq!(size.limit, limit);
            assert!(size.size > limit);
        }
        let err = enc.append_raw_packet(128, data).unwrap_err();
        let size = err.downcast::<PacketTooLarge>().unwrap();
        assert_eq!(size.limit, limit);
        assert!(size.size > limit);
        assert_eq!(enc.take().unwrap(), original);
        assert_eq!(buf.as_bytes().unwrap(), original);
    }

    #[test]
    fn raw_packet_frames_multibyte_id_and_body() {
        let mut enc = PacketEncoder::new();
        enc.append_raw_packet(300, &[7, 8]).unwrap();
        assert_eq!(&enc.take().unwrap()[..], &[4, 0xac, 2, 7, 8]);
    }

    #[cfg(feature = "compression")]
    #[test]
    fn raw_and_typed_frames_match_at_compression_threshold() {
        let packet = KeepAliveS2c { id: 123 };
        let body = packet.id.to_be_bytes();
        let len = VarInt(KeepAliveS2c::ID).written_size() + body.len();
        let mut enc = PacketEncoder::new();
        for threshold in [len, len + 1] {
            enc.set_compression(CompressionThreshold(threshold as i32));
            enc.append_packet(&packet).unwrap();
            let expected = enc.take().unwrap();
            enc.append_raw_packet(KeepAliveS2c::ID, &body).unwrap();
            assert_eq!(enc.take().unwrap(), expected);
        }
    }

    #[test]
    fn oversized_packet_preserves_previous_frames() {
        let limit = MAX_PACKET_SIZE as usize;
        assert_oversized_rollback(&vec![0; limit], CompressionThreshold(-1), limit);
    }

    #[cfg(feature = "compression")]
    #[test]
    fn compressed_packet_round_trips_at_decompressed_limit() {
        let threshold = CompressionThreshold(256);
        let mut encoder = PacketEncoder::new();
        encoder.set_compression(threshold);
        let mut decoder = crate::decode::PacketDecoder::new();
        decoder.set_compression(threshold);

        let header = VarInt(SetEntityDataS2c::ID).written_size() + VarInt(1).written_size();
        let data = vec![0; MAX_UNCOMPRESSED_SIZE - header];
        let packet = SetEntityDataS2c {
            entity_id: VarInt(1),
            tracked_values: RawBytes(&data),
        };
        encoder.append_packet(&packet).unwrap();
        decoder.queue_bytes(encoder.take().unwrap());
        let frame = decoder.try_next_packet().unwrap().unwrap();
        assert_eq!(
            frame.decode::<SetEntityDataS2c>().unwrap().tracked_values.0,
            data
        );

        // A declared length over the limit must fail before decompression.
        let mut buf = vec![4];
        VarInt(MAX_UNCOMPRESSED_SIZE as i32 + 1)
            .encode(&mut buf)
            .unwrap();
        decoder.queue_slice(&buf);
        assert!(
            decoder
                .try_next_packet()
                .unwrap_err()
                .to_string()
                .contains("out of bounds")
        );
    }

    #[cfg(feature = "compression")]
    #[test]
    fn oversized_compressed_packet_preserves_previous_frames() {
        use rand::{Rng, SeedableRng, rngs::StdRng};

        let limit = MAX_PACKET_SIZE as usize;
        let mut data = vec![0; limit];
        StdRng::seed_from_u64(42).fill_bytes(&mut data);
        assert_oversized_rollback(&data, CompressionThreshold(256), limit);
        assert_oversized_rollback(&data, CompressionThreshold(i32::MAX), limit);
        assert_oversized_rollback(
            &vec![0; MAX_UNCOMPRESSED_SIZE],
            CompressionThreshold(256),
            MAX_UNCOMPRESSED_SIZE,
        );
    }

    #[test]
    fn unhandled_nbt_error_invalidates_the_batch() {
        use crate::packets::play::SystemChatS2c;
        use chunkedge_binary::IntoTextComponent;

        let packet = SystemChatS2c {
            chat: "a".repeat(65536).into_cow_text_component(),
            overlay: false,
        };
        let mut encoder = PacketEncoder::new();
        encoder.write_packet(&KeepAliveS2c { id: 1 });
        assert!(encoder.write_packet_fallible(&packet).is_err());
        assert!(!encoder.take().unwrap().is_empty());

        encoder.write_packet(&packet);
        encoder.write_packet(&KeepAliveS2c { id: 2 });
        assert!(encoder.take().is_err());
        assert!(encoder.take().is_err());
        encoder.clear();
        assert!(encoder.take().unwrap().is_empty());
    }

    #[test]
    fn failed_front_write_invalidates_queued_and_later_packets() {
        let mut encoder = PacketEncoder::new();
        encoder.write_packet(&KeepAliveS2c { id: 1 });
        encoder.write_packet_front(&HelloC2s {
            username: Bounded("12345678901234567"),
            profile_id: uuid::Uuid::nil(),
        });
        encoder.write_packet(&KeepAliveS2c { id: 2 });
        let error = encoder.take().unwrap_err();
        assert!(error.0.is::<chunkedge_binary::BoundExceeded>());
        assert!(encoder.take().is_err());
    }

    #[test]
    fn oversized_field_rolls_back_packet_id() {
        let mut encoder = PacketEncoder::new();
        let err = encoder
            .append_packet(&HelloC2s {
                username: Bounded("12345678901234567"),
                profile_id: uuid::Uuid::nil(),
            })
            .unwrap_err();
        let size = err
            .downcast_ref::<chunkedge_binary::BoundExceeded>()
            .unwrap();
        assert_eq!((size.size, size.limit), (17, 16));
        assert!(encoder.take().unwrap().is_empty());
    }
}
