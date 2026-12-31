use std::io;
use std::io::ErrorKind;
use std::sync::Arc;

use chunkedge_protocol::CompressionThreshold;
use chunkedge_protocol::decode::{PacketDecoder, PacketFrame};
use chunkedge_protocol::encode::PacketEncoder;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::RwLock;

pub(crate) struct PacketIoReader {
    reader: tokio::io::ReadHalf<tokio::net::TcpStream>,
    dec: PacketDecoder,
    threshold: Arc<RwLock<CompressionThreshold>>,
}

impl PacketIoReader {
    pub(crate) async fn recv_packet_raw(&mut self) -> anyhow::Result<PacketFrame> {
        loop {
            let threshold = *self.threshold.read().await;
            self.dec.set_compression(threshold);

            if let Some(frame) = self.dec.try_next_packet()? {
                // self.logger
                //     .log("Unknown".to_string(), self.direction.clone(), frame.clone());

                return Ok(frame);
            }

            self.dec.reserve(READ_BUF_SIZE);
            let mut buf = self.dec.take_capacity();

            if self.reader.read_buf(&mut buf).await? == 0 {
                return Err(io::Error::from(ErrorKind::UnexpectedEof).into());
            }

            // This should always be an O(1) unsplit because we reserved space earlier and
            // the call to `read_buf` shouldn't have grown the allocation.
            self.dec.queue_bytes(buf);
        }
    }
}

pub(crate) struct PacketIoWriter {
    writer: tokio::io::WriteHalf<tokio::net::TcpStream>,
    enc: PacketEncoder,
    threshold: Arc<RwLock<CompressionThreshold>>,
}

impl PacketIoWriter {
    pub(crate) async fn send_packet_raw(&mut self, frame: &PacketFrame) -> anyhow::Result<()> {
        let threshold = *self.threshold.read().await;
        self.send_with_threshold(frame, threshold).await
    }

    pub(crate) async fn send_with_threshold(
        &mut self,
        frame: &PacketFrame,
        threshold: CompressionThreshold,
    ) -> anyhow::Result<()> {
        self.enc.set_compression(threshold);

        self.enc.append_raw_packet(frame.id, &frame.body)?;
        let bytes = self.enc.take()?;
        self.writer.write_all(&bytes).await?;
        self.writer.flush().await?;
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn set_threshold_lock(&mut self, threshold: Arc<RwLock<CompressionThreshold>>) {
        self.threshold = threshold;
    }

    pub(crate) async fn shutdown(&mut self) -> std::io::Result<()> {
        self.writer.shutdown().await?;
        Ok(())
    }
}

pub(crate) struct PacketIo {
    stream: TcpStream,
    enc: PacketEncoder,
    dec: PacketDecoder,
}

const READ_BUF_SIZE: usize = 1024;

impl PacketIo {
    pub(crate) fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            enc: PacketEncoder::new(),
            dec: PacketDecoder::new(),
        }
    }

    pub(crate) fn split(
        self,
        threshold: Arc<RwLock<CompressionThreshold>>,
    ) -> (PacketIoReader, PacketIoWriter) {
        let (reader, writer) = tokio::io::split(self.stream);

        (
            PacketIoReader {
                reader,
                dec: self.dec,
                threshold: threshold.clone(),
            },
            PacketIoWriter {
                writer,
                enc: self.enc,
                threshold,
            },
        )
    }
}
