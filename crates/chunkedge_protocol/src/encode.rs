use std::io::Write;

#[cfg(feature = "encryption")]
use aes::cipher::KeyIvInit;
use anyhow::ensure;
use bytes::{BufMut, BytesMut};
use chunkedge_binary::{Encode, VarInt};
use tracing::warn;

#[cfg(feature = "compression")]
use crate::MAX_UNCOMPRESSED_SIZE;
use crate::{CompressionThreshold, MAX_PACKET_SIZE, Packet};

/// A packet or one of its fields exceeded a protocol size limit.
#[derive(Copy, Clone, Debug, thiserror::Error)]
#[error("{packet} exceeds the limit of {limit} {unit} (got {size})")]
pub struct PacketTooLarge {
    pub packet: &'static str,
    pub unit: &'static str,
    pub size: usize,
    pub limit: usize,
}

fn check_size<P: Packet>(size: usize, limit: usize) -> anyhow::Result<()> {
    ensure!(
        size <= limit,
        PacketTooLarge {
            packet: P::NAME,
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

#[derive(Default)]
pub struct PacketEncoder {
    buf: BytesMut,
    #[cfg(feature = "compression")]
    compress_buf: Vec<u8>,
    #[cfg(feature = "compression")]
    threshold: CompressionThreshold,
    #[cfg(feature = "encryption")]
    cipher: Option<Cipher>,
}

impl PacketEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn append_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes)
    }

    pub fn prepend_packet<P>(&mut self, pkt: &P) -> anyhow::Result<()>
    where
        P: Packet + Encode,
    {
        let start_len = self.buf.len();
        self.append_packet(pkt)?;

        let end_len = self.buf.len();
        let total_packet_len = end_len - start_len;

        // 1) Move everything back by the length of the packet.
        // 2) Move the packet to the new space at the front.
        // 3) Truncate the old packet away.
        self.buf.put_bytes(0, total_packet_len);
        self.buf.copy_within(..end_len, total_packet_len);
        self.buf.copy_within(total_packet_len + start_len.., 0);
        self.buf.truncate(end_len);

        Ok(())
    }

    /// Appends a complete frame. On failure the previous contents are preserved.
    pub fn append_packet<P: Packet + Encode>(&mut self, pkt: &P) -> anyhow::Result<()> {
        let start = self.buf.len();
        let result = self.encode_packet(pkt);
        if result.is_err() {
            self.buf.truncate(start);
        }
        result
    }

    #[allow(clippy::needless_borrows_for_generic_args)]
    fn encode_packet<P>(&mut self, pkt: &P) -> anyhow::Result<()>
    where
        P: Packet + Encode,
    {
        let start_len = self.buf.len();

        pkt.encode_with_id((&mut self.buf).writer())?;

        let data_len = self.buf.len() - start_len;

        #[cfg(feature = "compression")]
        if self.threshold.0 >= 0 {
            use std::io::Read;

            use flate2::Compression;
            use flate2::bufread::ZlibEncoder;

            if data_len >= self.threshold.0 as usize {
                check_size::<P>(data_len, MAX_UNCOMPRESSED_SIZE)?;
                let mut z = ZlibEncoder::new(&self.buf[start_len..], Compression::new(4));

                self.compress_buf.clear();

                let data_len_size = VarInt(data_len as i32).written_size();

                let packet_len = data_len_size + z.read_to_end(&mut self.compress_buf)?;

                check_size::<P>(packet_len, MAX_PACKET_SIZE as usize)?;

                drop(z);

                self.buf.truncate(start_len);

                let mut writer = (&mut self.buf).writer();

                VarInt(packet_len as i32).encode(&mut writer)?;
                VarInt(data_len as i32).encode(&mut writer)?;
                self.buf.extend_from_slice(&self.compress_buf);
            } else {
                let data_len_size = 1;
                let packet_len = data_len_size + data_len;

                check_size::<P>(packet_len, MAX_PACKET_SIZE as usize)?;

                let packet_len_size = VarInt(packet_len as i32).written_size();

                let data_prefix_len = packet_len_size + data_len_size;

                self.buf.put_bytes(0, data_prefix_len);
                self.buf
                    .copy_within(start_len..start_len + data_len, start_len + data_prefix_len);

                let mut front = &mut self.buf[start_len..];

                VarInt(packet_len as i32).encode(&mut front)?;
                // Zero for no compression on this packet.
                VarInt(0).encode(front)?;
            }

            return Ok(());
        }

        let packet_len = data_len;

        check_size::<P>(packet_len, MAX_PACKET_SIZE as usize)?;

        let packet_len_size = VarInt(packet_len as i32).written_size();

        self.buf.put_bytes(0, packet_len_size);
        self.buf
            .copy_within(start_len..start_len + data_len, start_len + packet_len_size);

        let front = &mut self.buf[start_len..];
        VarInt(packet_len as i32).encode(front)?;

        Ok(())
    }

    /// Takes all the packets written so far and encrypts them if encryption is
    /// enabled.
    pub fn take(&mut self) -> BytesMut {
        #[cfg(feature = "encryption")]
        if let Some(cipher) = &mut self.cipher {
            cipher.encrypt(&mut self.buf);
        }

        self.buf.split()
    }

    pub fn clear(&mut self) {
        self.buf.clear();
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
    /// Logs encoding errors and reports oversized packets to the destination.
    fn write_packet<P: Packet + Encode>(&mut self, packet: &P) {
        if let Err(err) = self.write_packet_fallible(packet) {
            warn!("Failed to write packet '{}': {err:#}", P::NAME);
            if let Some(size) = err.downcast_ref::<PacketTooLarge>() {
                self.on_packet_too_large(*size);
            }
        }
    }

    /// Called when an oversized packet cannot be handled by the caller.
    /// Explicitly fallible writes leave recovery to the caller.
    fn on_packet_too_large(&mut self, _err: PacketTooLarge) {}

    /// Writes a packet to this object. The result of encoding the packet is
    /// returned.
    fn write_packet_fallible<P>(&mut self, packet: &P) -> anyhow::Result<()>
    where
        P: Packet + Encode;

    /// Copies raw packet data directly into this object. Don't use this unless
    /// you know what you're doing.
    fn write_packet_bytes(&mut self, bytes: &[u8]);
}

impl<W: WritePacket> WritePacket for &mut W {
    fn on_packet_too_large(&mut self, err: PacketTooLarge) {
        (**self).on_packet_too_large(err);
    }

    fn write_packet_fallible<P>(&mut self, packet: &P) -> anyhow::Result<()>
    where
        P: Packet + Encode,
    {
        (*self).write_packet_fallible(packet)
    }

    fn write_packet_bytes(&mut self, bytes: &[u8]) {
        (*self).write_packet_bytes(bytes)
    }
}

impl<T: WritePacket> WritePacket for bevy_ecs::world::Mut<'_, T> {
    fn on_packet_too_large(&mut self, err: PacketTooLarge) {
        self.as_mut().on_packet_too_large(err);
    }

    fn write_packet_fallible<P>(&mut self, packet: &P) -> anyhow::Result<()>
    where
        P: Packet + Encode,
    {
        self.as_mut().write_packet_fallible(packet)
    }

    fn write_packet_bytes(&mut self, bytes: &[u8]) {
        self.as_mut().write_packet_bytes(bytes)
    }
}

/// An implementor of [`WritePacket`] backed by a `Vec` mutable reference.
///
/// Packets are written by appending to the contained vec. If an error occurs
/// while writing, the written bytes are truncated away.
#[derive(Debug)]
pub struct PacketWriter<'a> {
    pub buf: &'a mut Vec<u8>,
    pub threshold: CompressionThreshold,
    /// A failed non-fallible write invalidates this batch for its recipients.
    pub oversized: Option<PacketTooLarge>,
}

impl<'a> PacketWriter<'a> {
    pub fn new(buf: &'a mut Vec<u8>, threshold: CompressionThreshold) -> Self {
        Self {
            buf,
            threshold,
            oversized: None,
        }
    }
}

impl WritePacket for PacketWriter<'_> {
    fn on_packet_too_large(&mut self, err: PacketTooLarge) {
        self.oversized = Some(err);
    }
    #[cfg_attr(not(feature = "compression"), track_caller)]
    fn write_packet_fallible<P>(&mut self, pkt: &P) -> anyhow::Result<()>
    where
        P: Packet + Encode,
    {
        let start = self.buf.len();

        let res;

        if self.threshold.0 >= 0 {
            #[cfg(feature = "compression")]
            {
                res = encode_packet_compressed(self.buf, pkt, self.threshold.0 as u32);
            }

            #[cfg(not(feature = "compression"))]
            {
                panic!("\"compression\" feature must be enabled to write compressed packets");
            }
        } else {
            res = encode_packet(self.buf, pkt)
        };

        if res.is_err() {
            self.buf.truncate(start);
        }

        res
    }

    fn write_packet_bytes(&mut self, bytes: &[u8]) {
        if let Err(e) = self.buf.write_all(bytes) {
            warn!("failed to write packet bytes: {e:#}");
        }
    }
}

impl WritePacket for PacketEncoder {
    fn write_packet_fallible<P>(&mut self, packet: &P) -> anyhow::Result<()>
    where
        P: Packet + Encode,
    {
        self.append_packet(packet)
    }

    fn write_packet_bytes(&mut self, bytes: &[u8]) {
        self.append_bytes(bytes)
    }
}

fn encode_packet<P>(buf: &mut Vec<u8>, pkt: &P) -> anyhow::Result<()>
where
    P: Packet + Encode,
{
    let start_len = buf.len();

    pkt.encode_with_id(&mut *buf)?;

    let packet_len = buf.len() - start_len;

    check_size::<P>(packet_len, MAX_PACKET_SIZE as usize)?;

    let packet_len_size = VarInt(packet_len as i32).written_size();

    buf.put_bytes(0, packet_len_size);
    buf.copy_within(
        start_len..start_len + packet_len,
        start_len + packet_len_size,
    );

    let front = &mut buf[start_len..];
    VarInt(packet_len as i32).encode(front)?;

    Ok(())
}

#[cfg(feature = "compression")]
#[allow(clippy::needless_borrows_for_generic_args)]
fn encode_packet_compressed<P>(buf: &mut Vec<u8>, pkt: &P, threshold: u32) -> anyhow::Result<()>
where
    P: Packet + Encode,
{
    use std::io::Read;

    use flate2::Compression;
    use flate2::bufread::ZlibEncoder;

    let start_len = buf.len();

    pkt.encode_with_id(&mut *buf)?;

    let data_len = buf.len() - start_len;

    if data_len >= threshold as usize {
        check_size::<P>(data_len, MAX_UNCOMPRESSED_SIZE)?;
        let mut z = ZlibEncoder::new(&buf[start_len..], Compression::new(4));

        let mut scratch = vec![];

        let packet_len = VarInt(data_len as i32).written_size() + z.read_to_end(&mut scratch)?;

        check_size::<P>(packet_len, MAX_PACKET_SIZE as usize)?;

        drop(z);

        buf.truncate(start_len);

        VarInt(packet_len as i32).encode(&mut *buf)?;
        VarInt(data_len as i32).encode(&mut *buf)?;
        buf.extend_from_slice(&scratch);
    } else {
        let data_len_size = 1;
        let packet_len = data_len_size + data_len;

        check_size::<P>(packet_len, MAX_PACKET_SIZE as usize)?;

        let packet_len_size = VarInt(packet_len as i32).written_size();

        let data_prefix_len = packet_len_size + data_len_size;

        buf.put_bytes(0, data_prefix_len);
        buf.copy_within(start_len..start_len + data_len, start_len + data_prefix_len);

        let mut front = &mut buf[start_len..];

        VarInt(packet_len as i32).encode(&mut front)?;
        // Zero for no compression on this packet.
        VarInt(0).encode(front)?;
    }

    Ok(())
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
        let original = enc.buf.clone();
        let mut buf = original.to_vec();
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
        assert_eq!(enc.take(), original);
        assert_eq!(buf, original);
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
        decoder.queue_bytes(encoder.take());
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
    fn oversized_field_rolls_back_packet_id() {
        let mut encoder = PacketEncoder::new();
        let err = encoder
            .append_packet(&HelloC2s {
                username: Bounded("12345678901234567"),
                profile_id: uuid::Uuid::nil(),
            })
            .unwrap_err();
        let size = err.downcast_ref::<PacketTooLarge>().unwrap();
        assert_eq!(
            (size.packet, size.size, size.limit),
            (HelloC2s::NAME, 17, 16)
        );
        assert!(encoder.take().is_empty());
    }
}
