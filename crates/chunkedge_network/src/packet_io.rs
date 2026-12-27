use std::io::ErrorKind;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{io, mem};

use anyhow::{bail, ensure};
use bytes::BytesMut;
use chunkedge_binary::{Decode, Encode};
use chunkedge_protocol::encode::PacketTooLarge;
use chunkedge_protocol::packets::{configuration, login};
use chunkedge_protocol::{CompressionThreshold, IntoTextComponent, JsonText, Packet, PacketState};
use chunkedge_server::client::{ClientBundleArgs, ClientConnection, ReceivedPacket};
use chunkedge_server::protocol::decode::PacketFrame;
use chunkedge_server::protocol::{PacketDecoder, PacketEncoder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::byte_channel::{ByteSender, TrySendError, byte_channel};
use crate::{CleanupOnDrop, ConfigurationPackets, NewClientInfo};

pub(crate) struct PacketIo {
    stream: TcpStream,
    enc: PacketEncoder,
    dec: PacketDecoder,
    frame: PacketFrame,
}

const READ_BUF_SIZE: usize = 4096;

impl PacketIo {
    pub(crate) fn new(stream: TcpStream, enc: PacketEncoder, dec: PacketDecoder) -> Self {
        Self {
            stream,
            enc,
            dec,
            frame: PacketFrame {
                id: -1,
                body: BytesMut::new(),
            },
        }
    }

    pub(crate) async fn send_packet<P>(&mut self, pkt: &P) -> anyhow::Result<()>
    where
        P: Packet + Encode,
    {
        if let Err(err) = self.enc.append_packet(pkt) {
            if err.is::<PacketTooLarge>() {
                self.disconnect_oversized(P::STATE).await?;
            }
            return Err(err);
        }
        self.flush().await
    }

    /// The packets must already be framed and compressed for this connection.
    pub(crate) async fn send_configuration_packets(
        &mut self,
        packets: ConfigurationPackets,
    ) -> anyhow::Result<()> {
        match packets {
            Ok(bytes) => self.enc.append_bytes(&bytes),
            Err(err) => {
                self.disconnect_oversized(PacketState::Configuration)
                    .await?;
                return Err(err.into());
            }
        }
        self.flush().await
    }

    async fn disconnect_oversized(&mut self, state: PacketState) -> anyhow::Result<()> {
        match state {
            PacketState::Login => self.enc.append_packet(&login::LoginDisconnectS2c {
                reason: std::borrow::Cow::Owned(JsonText(PacketTooLarge::REASON.into())),
            })?,
            PacketState::Configuration => {
                self.enc.append_packet(&configuration::DisconnectS2c {
                    reason: PacketTooLarge::REASON.into_cow_text_component(),
                })?
            }
            _ => return Ok(()),
        }
        self.flush().await
    }

    async fn flush(&mut self) -> anyhow::Result<()> {
        let bytes = self.enc.take();
        self.stream.write_all(&bytes).await?;
        Ok(())
    }

    pub(crate) async fn recv_packet<'a, P>(&'a mut self) -> anyhow::Result<P>
    where
        P: Packet + Decode<'a>,
    {
        self.recv_frame().await?;
        self.frame.decode()
    }

    /// Brand and mod metadata can arrive between configuration responses.
    pub(crate) async fn recv_configuration<'a, P: Packet + Decode<'a>>(
        &'a mut self,
    ) -> anyhow::Result<P> {
        use chunkedge_protocol::packets::configuration::CustomPayloadC2s;
        loop {
            self.recv_frame().await?;
            if self.frame.id != CustomPayloadC2s::ID {
                return self.frame.decode();
            }
            self.frame.decode::<CustomPayloadC2s>()?;
        }
    }

    async fn recv_frame(&mut self) -> anyhow::Result<()> {
        loop {
            if let Some(frame) = self.dec.try_next_packet()? {
                self.frame = frame;
                return Ok(());
            }

            self.dec.reserve(READ_BUF_SIZE);
            let mut buf = self.dec.take_capacity();

            if self.stream.read_buf(&mut buf).await? == 0 {
                return Err(io::Error::from(ErrorKind::UnexpectedEof).into());
            }

            // This should always be an O(1) unsplit because we reserved space earlier and
            // the call to `read_buf` shouldn't have grown the allocation.
            self.dec.queue_bytes(buf);
        }
    }

    pub(crate) fn set_compression(&mut self, threshold: CompressionThreshold) {
        self.enc.set_compression(threshold);
        self.dec.set_compression(threshold);
    }

    pub(crate) fn enable_encryption(&mut self, session: &crate::session::Session) {
        self.enc
            .enable_encryption(&session.outbound, &session.outbound_iv);
        self.dec
            .enable_encryption(&session.inbound, &session.inbound_iv);
    }

    pub(crate) fn into_client_args(
        mut self,
        info: NewClientInfo,
        online_mode: bool,
        incoming_byte_limit: usize,
        outgoing_byte_limit: usize,
        outgoing_pending_byte_limit: usize,
        cleanup: CleanupOnDrop,
    ) -> ClientBundleArgs {
        let (incoming_sender, incoming_receiver) = flume::unbounded();

        let incoming_byte_limit = incoming_byte_limit.min(Semaphore::MAX_PERMITS);

        let recv_sem = Arc::new(Semaphore::new(incoming_byte_limit));
        let recv_sem_clone = recv_sem.clone();

        let (mut reader, mut writer) = self.stream.into_split();

        let reader_task = tokio::spawn(async move {
            let mut buf = BytesMut::new();

            loop {
                let frame = match self.dec.try_next_packet() {
                    Ok(Some(frame)) => frame,
                    Ok(None) => {
                        // Incomplete packet. Need more data.

                        buf.reserve(READ_BUF_SIZE);
                        match reader.read_buf(&mut buf).await {
                            Ok(0) => break, // Reader is at EOF.
                            Ok(_) => {}
                            Err(e) => {
                                debug!("error reading data from stream: {e}");
                                break;
                            }
                        }

                        self.dec.queue_bytes(buf.split());

                        continue;
                    }
                    Err(e) => {
                        warn!("error decoding packet frame: {e:#}");
                        break;
                    }
                };

                let timestamp = Instant::now();

                // Estimate memory usage of this packet.
                let cost = mem::size_of::<ReceivedPacket>() + frame.body.len();

                if cost > incoming_byte_limit {
                    debug!(
                        cost,
                        incoming_byte_limit,
                        "cost of received packet is greater than the incoming memory limit"
                    );
                    // We would never acquire enough permits, so we should exit instead of getting
                    // stuck.
                    break;
                }

                // Wait until there's enough space for this packet.
                let Ok(permits) = recv_sem.acquire_many(cost as u32).await else {
                    // Semaphore closed.
                    break;
                };

                // The permits will be added back on the other side of the channel.
                permits.forget();

                let packet = ReceivedPacket {
                    timestamp,
                    id: frame.id,
                    body: frame.body.freeze(),
                };

                if incoming_sender.try_send(packet).is_err() {
                    // Channel closed.
                    break;
                }
            }
        });

        let (outgoing_sender, mut outgoing_receiver) = byte_channel(outgoing_byte_limit);

        let writer_task = tokio::spawn(async move {
            loop {
                let bytes = match outgoing_receiver.recv_async().await {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        debug!("error receiving packet data: {e}");
                        break;
                    }
                };

                if let Err(e) = writer.write_all(&bytes).await {
                    debug!("error writing data to stream: {e}");
                    break;
                }
            }
        });

        ClientBundleArgs {
            online_mode,
            username: info.username,
            uuid: info.uuid,
            ip: info.ip,
            // TODO: limit this by the server
            view_distance: info.view_distance,
            locale: info.locale,
            chat_mode: info.chat_mode,
            chat_colors: info.chat_colors,
            displayed_skin_parts: info.displayed_skin_parts,
            main_arm: info.main_arm,
            enable_text_filtering: info.enable_text_filtering,
            allow_server_listings: info.allow_server_listings,
            particle_mode: info.particle_mode,
            properties: info.properties.0,
            conn: Box::new(RealClientConnection {
                send: OutgoingPackets {
                    sender: outgoing_sender,
                    pending: BytesMut::new(),
                    pending_byte_limit: outgoing_pending_byte_limit,
                },
                recv: incoming_receiver,
                recv_sem: recv_sem_clone,
                reader_task,
                writer_task: Some(writer_task),
                runtime: tokio::runtime::Handle::current(),
                _cleanup: cleanup,
            }),
            enc: self.enc,
        }
    }
}

struct RealClientConnection {
    send: OutgoingPackets,
    recv: flume::Receiver<ReceivedPacket>,
    /// Limits the amount of data queued in the `recv` channel. Each permit
    /// represents one byte.
    recv_sem: Arc<Semaphore>,
    _cleanup: CleanupOnDrop,
    reader_task: JoinHandle<()>,
    writer_task: Option<JoinHandle<()>>,
    runtime: tokio::runtime::Handle,
}

impl ClientConnection for RealClientConnection {
    fn try_send(&mut self, bytes: BytesMut) -> anyhow::Result<()> {
        self.send.try_send(bytes)
    }

    fn send_final(&mut self, bytes: BytesMut) -> anyhow::Result<()> {
        self.send.try_send(bytes)?;
        self.send.sender.finish(self.send.pending.split());
        // Removing the client must not abort a queued disconnect. Bound the
        // drain time in case the peer has stopped reading.
        if let Some(mut writer) = self.writer_task.take() {
            self.runtime.spawn(async move {
                if tokio::time::timeout(Duration::from_secs(5), &mut writer)
                    .await
                    .is_err()
                {
                    writer.abort();
                }
            });
        }
        Ok(())
    }

    fn try_recv(&mut self) -> anyhow::Result<Option<ReceivedPacket>> {
        match self.recv.try_recv() {
            Ok(packet) => {
                let cost = mem::size_of::<ReceivedPacket>() + packet.body.len();

                // Add the permits back that we removed earlier.
                self.recv_sem.add_permits(cost);

                Ok(Some(packet))
            }
            Err(flume::TryRecvError::Empty) => Ok(None),
            Err(flume::TryRecvError::Disconnected) => bail!("client disconnected"),
        }
    }

    fn len(&self) -> usize {
        self.recv.len()
    }
}

/// Holds already encoded (and, in online mode, encrypted) stream bytes until
/// the network channel accepts them. Retrying must not encode or encrypt again.
struct OutgoingPackets {
    sender: ByteSender,
    pending: BytesMut,
    pending_byte_limit: usize,
}

impl OutgoingPackets {
    fn try_send(&mut self, bytes: BytesMut) -> anyhow::Result<()> {
        self.pending.unsplit(bytes);
        match self.sender.try_send(self.pending.split()) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(remaining)) => {
                self.pending = remaining;
                ensure!(
                    self.pending.len() <= self.pending_byte_limit,
                    "pending outgoing data exceeds configured limit of {} bytes ({} bytes remaining)",
                    self.pending_byte_limit,
                    self.pending.len()
                );
                Ok(())
            }
            Err(TrySendError::Disconnected(_)) => bail!("client disconnected"),
        }
    }
}

impl Drop for RealClientConnection {
    fn drop(&mut self) {
        if let Some(writer) = &self.writer_task {
            writer.abort();
        }
        self.reader_task.abort();
    }
}
