mod packet_io;
mod packet_registry;

use std::borrow::Cow;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::bail;
use bytes::{BufMut, BytesMut};
use chunkedge_binary::{Decode, Encode};
use chunkedge_protocol::decode::PacketFrame;
use chunkedge_protocol::packets::handshake::IntentionC2s;
use chunkedge_protocol::packets::handshake::intention_c2s::HandShakeIntent;
use chunkedge_protocol::packets::login::{
    ApplyOptionsS2c, KeyS2c, LoginAcknowledgedC2s, LoginDisconnectS2c, LoginFinishedS2c,
    OptionsAppliedC2s, SetupCompressionS2c,
};
use chunkedge_protocol::packets::{configuration, play};
use chunkedge_protocol::text::color::NamedColor;
use chunkedge_protocol::text::{Color, IntoText};
use chunkedge_protocol::{
    CompressionThreshold, JsonText, Packet as ChunkEdgePacket, PacketSide, PacketState,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::RwLock;
use tokio::task::JoinHandle;

use crate::packet_io::PacketIo;
pub use crate::packet_registry::{Packet, PacketRegistry};

include!(concat!(env!("OUT_DIR"), "/packets.rs"));

/// Messages for talking to the running proxy task
#[derive(Debug, Clone)]
pub enum ProxyMessage {
    Stop,
    // In the future there could be a message like
    // InjectPacket(SocketAddr, PacketFrame)
}

#[derive(Debug)]
pub enum DisconnectionReason {
    OnlineModeRequired,
    Error(anyhow::Error),
}

/// Messages sent by the proxy for the controlling GUI/CLI.
#[derive(Debug)]
pub enum ProxyLog {
    /// A new client has connected to the listener.
    ClientConnected(SocketAddr),
    /// A client has disconnected from the listener.
    ClientDisconnected(SocketAddr, DisconnectionReason),
}

pub struct Proxy {
    pub main_task: JoinHandle<anyhow::Result<()>>,
    pub message_tx: flume::Sender<ProxyMessage>,
    pub logs_rx: flume::Receiver<ProxyLog>,
    pub packet_registry: Arc<RwLock<PacketRegistry>>,
}

impl Proxy {
    /// Creates a new proxy, and starts its listener task.
    pub async fn start(listener_addr: SocketAddr, server_addr: SocketAddr) -> anyhow::Result<Self> {
        let (message_tx, message_rx) = flume::unbounded();
        let (logs_tx, logs_rx) = flume::unbounded();

        let packet_registry = Arc::new(RwLock::new({
            let registry = PacketRegistry::new();
            registry.register_all(&STD_PACKETS);
            registry
        }));

        let main_task = tokio::spawn(Self::run_main_task(
            packet_registry.clone(),
            TcpListener::bind(listener_addr).await?,
            server_addr,
            message_rx,
            logs_tx,
        ));

        Ok(Self {
            main_task,
            message_tx,
            logs_rx,
            packet_registry,
        })
    }

    /// Subscribes to the proxy's packet registry.
    pub async fn subscribe(&self) -> flume::Receiver<Packet> {
        self.packet_registry.read().await.subscribe()
    }

    /// Sends a request to stop the proxy and awaits its task's termination.
    /// There's a hardcoded 5 second long timeout after which the task is
    /// considered unresponsive and automatically aborted.
    pub async fn stop(self) {
        // The task may have already stopped, so we can ignore a Disconnected error
        let _ = self.message_tx.send_async(ProxyMessage::Stop).await;

        let abort_handle = self.main_task.abort_handle();
        tokio::select! {
            _ = self.main_task => {},

            // If the main task doesn't stop after 5 seconds, we force terminate it
            () = tokio::time::sleep(Duration::from_secs(5)) => {
                abort_handle.abort();
            },
        }
    }

    /// The main listener task is responsible for handling the TCP listener and
    /// managing child tasks for each client connected to the inspector.
    async fn run_main_task(
        packet_registry: Arc<RwLock<PacketRegistry>>,
        listener: TcpListener,
        server_addr: SocketAddr,
        message_rx: flume::Receiver<ProxyMessage>,
        logs_tx: flume::Sender<ProxyLog>,
    ) -> anyhow::Result<()> {
        let mut individual_tasks = vec![];
        loop {
            tokio::select! {
                r = listener.accept() => {
                    let (stream, addr) = r?;

                    logs_tx.send_async(ProxyLog::ClientConnected(addr)).await?;
                    individual_tasks.push(tokio::spawn(Self::run_individual_proxy(
                        stream,
                        TcpStream::connect(server_addr).await?,
                        logs_tx.clone(),
                        packet_registry.clone(),
                    )));
                }
                m = message_rx.recv_async() => match m {
                    Ok(ProxyMessage::Stop) | Err(_) => {
                        tracing::trace!("Stopping the proxy task...");

                        // TODO: stop these tasks properly instead of just leaving the TCP connections for timeout
                        for task in individual_tasks.drain(..) {
                            task.abort();
                        }

                        return Ok(());
                    }
                }
            }
        }
    }

    /// Each client connected to the inspector is handled in its own individual
    /// task, defined here.
    async fn run_individual_proxy(
        client: TcpStream,
        server: TcpStream,
        a_logs_tx: flume::Sender<ProxyLog>,
        packet_registry: Arc<RwLock<PacketRegistry>>,
    ) -> anyhow::Result<()> {
        let client_addr = client.peer_addr()?;

        let client = PacketIo::new(client);
        let server = PacketIo::new(server);

        let a_threshold = Arc::new(RwLock::new(CompressionThreshold::DEFAULT));
        let (mut client_reader, mut client_writer) = client.split(a_threshold.clone());
        let (mut server_reader, mut server_writer) = server.split(a_threshold.clone());

        let pending = Arc::new(RwLock::new(None));
        let requested = pending.clone();
        let a_state = Arc::new(RwLock::new(PacketState::Handshake));

        let registry = packet_registry.clone();
        let state_lock = a_state.clone();
        let threshold_lock = a_threshold.clone();
        let logs_tx = a_logs_tx.clone();
        let c2s = tokio::spawn(async move {
            loop {
                // client to server handling
                let packet = match client_reader.recv_packet_raw().await {
                    Ok(packet) => packet,
                    Err(e) => {
                        server_writer.shutdown().await?;
                        logs_tx
                            .send_async(ProxyLog::ClientDisconnected(
                                client_addr,
                                DisconnectionReason::Error(e),
                            ))
                            .await?;

                        bail!("connection error");
                    }
                };

                let state = *state_lock.read().await;

                registry
                    .write()
                    .await
                    .process(
                        PacketSide::Serverbound,
                        state,
                        *threshold_lock.read().await,
                        &packet,
                    )
                    .await?;

                if state == PacketState::Handshake
                    && let Some(handshake) = extrapolate_packet::<IntentionC2s>(&packet)
                {
                    *state_lock.write().await = match handshake.intent {
                        HandShakeIntent::Status => PacketState::Status,
                        HandShakeIntent::Login => PacketState::Login,
                        HandShakeIntent::Transfer => panic!("transfer intent is not supported"),
                    };
                }
                if state == PacketState::Login
                    && extrapolate_packet::<LoginAcknowledgedC2s>(&packet).is_some()
                {
                    *state_lock.write().await = PacketState::Configuration;
                }
                if state == PacketState::Play
                    && extrapolate_packet::<play::ConfigurationAcknowledgedC2s>(&packet).is_some()
                {
                    *state_lock.write().await = PacketState::Configuration;
                }
                if state == PacketState::Configuration
                    && extrapolate_packet::<configuration::FinishConfigurationC2s>(&packet)
                        .is_some()
                {
                    *state_lock.write().await = PacketState::Play;
                }

                if state == PacketState::Login
                    && (packet.id == LoginAcknowledgedC2s::ID || packet.id == OptionsAppliedC2s::ID)
                    && let Some(threshold) = requested.write().await.take()
                {
                    // Forward the acknowledgement with the previous framing.
                    let mut current = threshold_lock.write().await;
                    server_writer.send_with_threshold(&packet, *current).await?;
                    *current = threshold;
                } else {
                    server_writer.send_packet_raw(&packet).await?;
                }
            }
        });

        let registry = packet_registry.clone();
        let state_lock = a_state.clone();
        let threshold_lock = a_threshold.clone();
        let logs_tx = a_logs_tx.clone();
        let s2c = tokio::spawn(async move {
            let mut setup = CompressionThreshold::DEFAULT;
            loop {
                // server to client handling
                let packet = match server_reader.recv_packet_raw().await {
                    Ok(packet) => packet,
                    Err(e) => {
                        client_writer.shutdown().await?;
                        return Err(e);
                    }
                };

                let state = *state_lock.read().await;

                registry
                    .write()
                    .await
                    .process(
                        PacketSide::Clientbound,
                        state,
                        *threshold_lock.read().await,
                        &packet,
                    )
                    .await?;

                // (The check is done in this if rather than the one above, to still send the
                // encryption request packet to the inspector)
                if state == PacketState::Login && extrapolate_packet::<KeyS2c>(&packet).is_some() {
                    // The server is requesting encryption, we can't support that

                    let disconnect_packet = LoginDisconnectS2c {
                        reason: Cow::Owned(JsonText(
                            "This server is running in online mode, which is unsupported by the \
                             Packet Inspector."
                                .into_text()
                                .color(Color::Named(NamedColor::Red)),
                        )),
                    };

                    client_writer
                        .send_packet_raw(&PacketFrame {
                            id: LoginDisconnectS2c::ID,
                            body: {
                                let mut writer = BytesMut::new().writer();
                                disconnect_packet.encode(&mut writer)?;
                                writer.into_inner()
                            },
                        })
                        .await?;

                    client_writer.shutdown().await?;

                    logs_tx
                        .send_async(ProxyLog::ClientDisconnected(
                            client_addr,
                            DisconnectionReason::OnlineModeRequired,
                        ))
                        .await?;

                    bail!("server is running in online mode");
                }

                if state == PacketState::Login {
                    if let Some(SetupCompressionS2c { threshold }) = extrapolate_packet(&packet) {
                        setup = CompressionThreshold(threshold.0);
                    }
                    let options = extrapolate_packet::<ApplyOptionsS2c>(&packet)
                        .map(|p| p.options)
                        .or_else(|| {
                            extrapolate_packet::<LoginFinishedS2c>(&packet).map(|p| p.options)
                        });
                    if options.is_some_and(|flags| flags.compression()) {
                        *pending.write().await = Some(setup);
                    }
                }
                client_writer.send_packet_raw(&packet).await?;
            }
        });

        // wait for either to finish
        tokio::select! {
            res = c2s => res?,
            res = s2c => res?,
        }
    }
}

fn extrapolate_packet<'a, P>(packet: &'a PacketFrame) -> Option<P>
where
    P: ChunkEdgePacket + Decode<'a> + Clone,
{
    if packet.id != P::ID {
        return None;
    }

    let mut r = &packet.body[..];
    let packet = P::decode(&mut r).ok()?;
    Some(packet)
}
