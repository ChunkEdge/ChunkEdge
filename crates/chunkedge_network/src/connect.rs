//! Handles new connections to the server and the log-in process.

use std::borrow::Cow;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use base64::prelude::*;
use bytes::Bytes;
use chunkedge_binary::{Bounded, Decode, RawBytes};
use chunkedge_lang::keys;
use chunkedge_protocol::JsonText;
use chunkedge_protocol::packets::configuration::select_known_packs_s2c::KnownPack;
use chunkedge_protocol::packets::configuration::{
    ClientInformationC2s, CustomPayloadS2c, FinishConfigurationC2s, FinishConfigurationS2c,
    RegistryDataS2c, SelectKnownPacksC2s, SelectKnownPacksS2c, UpdateEnabledFeaturesS2c,
};
use chunkedge_protocol::packets::login::{LoginAcknowledgedC2s, LoginFinishedS2c};
use chunkedge_protocol::packets::status::{
    PingRequestC2s, PongResponseS2c, StatusRequestC2s, StatusResponseS2c,
};
use chunkedge_protocol::profile::Property;
use chunkedge_server::client::Properties;
use chunkedge_server::protocol::packets::handshake::IntentionC2s;
use chunkedge_server::protocol::packets::handshake::intention_c2s::HandShakeIntent;
use chunkedge_server::protocol::packets::login::{
    ApplyOptionsS2c, ConnectionOptions, CustomQueryAnswerC2s, CustomQueryS2c, HelloC2s,
    LoginDisconnectS2c, OptionsAppliedC2s, SetupCompressionS2c,
};
use chunkedge_server::protocol::{PacketDecoder, PacketEncoder, VarInt};
use chunkedge_server::registry::RegistryCodec;
use chunkedge_server::text::{Color, IntoText};
use chunkedge_server::{
    CompressionThreshold, Ident, MINECRAFT_VERSION, PROTOCOL_VERSION, Text, ident,
};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream};
use tracing::{error, info, trace, warn};
use uuid::Uuid;

use crate::legacy_ping::try_handle_legacy_ping;
use crate::packet_io::PacketIo;
use crate::{CleanupOnDrop, ConnectionMode, NewClientInfo, ServerListPing, SharedNetworkState};

/// The modern forwarding protocol version ChunkEdge requests and accepts from Velocity.
pub const VELOCITY_SUPPORTED_VERSION: u8 = 4;

/// All connections use the same compression threshold. Encode the frozen
/// registries once and encrypt them separately for each connection.
pub(super) fn encode_registry_packets(
    codec: &RegistryCodec,
    threshold: CompressionThreshold,
) -> anyhow::Result<Bytes> {
    let mut encoder = PacketEncoder::new();
    encoder.set_compression(threshold);

    // Send full entries even for known packs. Protocol translators may forward
    // them to clients that have a different version of the vanilla pack.
    for (id, entries) in codec.registries() {
        encoder
            .append_packet(&RegistryDataS2c {
                id: id.as_str_ident().into(),
                entries: entries
                    .iter()
                    .map(|entry| {
                        (
                            entry.name.as_str_ident().into(),
                            Some(entry.element.clone()),
                        )
                    })
                    .collect(),
            })
            .with_context(|| format!("failed to encode registry {id}"))?;
    }
    Ok(encoder.take()?.freeze())
}

/// Accepts new connections to the server as they occur.
pub(super) async fn do_accept_loop(shared: SharedNetworkState, registry_packets: Bytes) {
    let listener = match TcpListener::bind(shared.0.address).await {
        Ok(listener) => listener,
        Err(e) => {
            error!("failed to start TCP listener: {e}");
            return;
        }
    };

    let timeout = Duration::from_secs(5);

    loop {
        let registry_packets = registry_packets.clone();
        match shared.0.connection_sema.clone().acquire_owned().await {
            Ok(permit) => match listener.accept().await {
                Ok((stream, remote_addr)) => {
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        if let Err(e) = tokio::time::timeout(
                            timeout,
                            handle_connection(shared, stream, remote_addr, registry_packets),
                        )
                        .await
                        {
                            warn!("initial connection timed out: {e}");
                        }

                        drop(permit);
                    });
                }
                Err(e) => {
                    error!("failed to accept incoming connection: {e}");
                }
            },
            // Closed semaphore indicates server shutdown.
            Err(_) => return,
        }
    }
}

async fn handle_connection(
    shared: SharedNetworkState,
    mut stream: TcpStream,
    remote_addr: SocketAddr,
    registry_packets: Bytes,
) {
    trace!("handling connection");

    if let Err(e) = stream.set_nodelay(true) {
        error!("failed to set TCP_NODELAY: {e}");
    }

    match try_handle_legacy_ping(&shared, &mut stream, remote_addr).await {
        Ok(true) => return, // Legacy ping succeeded.
        Ok(false) => {}     // No legacy ping.
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {}
        Err(e) => {
            warn!("legacy ping ended with error: {e:#}");
        }
    }

    let io = PacketIo::new(stream, PacketEncoder::new(), PacketDecoder::new());

    if let Err(e) = handle_handshake(shared, io, remote_addr, registry_packets).await {
        // EOF can happen if the client disconnects while joining, which isn't
        // very erroneous.
        if let Some(e) = e.downcast_ref::<io::Error>()
            && e.kind() == io::ErrorKind::UnexpectedEof
        {
            return;
        }
        warn!("connection ended with error: {e:#}");
    }
}

/// Basic information about a client, provided at the beginning of the
/// connection
#[derive(Default, Debug)]
pub struct HandshakeData {
    /// The protocol version of the client.
    pub protocol_version: i32,
    /// The address supplied by the client, including any query properties.
    pub server_address: String,
    /// The port that the client used to connect.
    pub server_port: u16,
}

async fn handle_handshake(
    shared: SharedNetworkState,
    mut io: PacketIo,
    remote_addr: SocketAddr,
    registry_packets: Bytes,
) -> anyhow::Result<()> {
    let handshake = io.recv_packet::<IntentionC2s>().await?;

    let next_state = handshake.intent;

    let handshake = HandshakeData {
        protocol_version: handshake.protocol_version.0,
        server_address: handshake.server_address.0.to_owned(),
        server_port: handshake.server_port,
    };

    match next_state {
        HandShakeIntent::Status => handle_status(shared, io, remote_addr, handshake)
            .await
            .context("handling status"),
        HandShakeIntent::Login => {
            match handle_login(&shared, &mut io, remote_addr, handshake, registry_packets)
                .await
                .context("handling login")?
            {
                Some((info, cleanup)) => {
                    let client = io.into_client_args(
                        info,
                        matches!(shared.connection_mode(), ConnectionMode::Online { .. }),
                        shared.0.incoming_byte_limit,
                        shared.0.outgoing_byte_limit,
                        shared.0.outgoing_pending_byte_limit,
                        cleanup,
                    );

                    let _ = shared.0.new_clients_send.send_async(client).await;

                    Ok(())
                }
                None => Ok(()),
            }
        }
        HandShakeIntent::Transfer => {
            // TODO: Implement
            bail!("transfer state is not yet implemented");
        }
    }
}

async fn handle_status(
    shared: SharedNetworkState,
    mut io: PacketIo,
    remote_addr: SocketAddr,
    handshake: HandshakeData,
) -> anyhow::Result<()> {
    io.recv_packet::<StatusRequestC2s>().await?;

    match shared
        .0
        .callbacks
        .inner
        .server_list_ping(&shared, remote_addr, &handshake)
        .await
    {
        ServerListPing::Respond {
            online_players,
            max_players,
            player_sample,
            mut description,
            contact,
            favicon_png,
            version_name,
            protocol,
        } => {
            // For pre-1.16 clients, replace all webcolors with their closest
            // normal colors Because webcolor support was only
            // added at 1.16.
            if handshake.protocol_version < 735 {
                fn fallback_webcolors(txt: &mut Text) {
                    if let Some(Color::Rgb(color)) = txt.color {
                        txt.color = Some(Color::Named(color.to_named_lossy()));
                    }
                    for child in &mut txt.extra {
                        fallback_webcolors(child);
                    }
                }

                fallback_webcolors(&mut description);
            }

            let mut json = json!({
                "version": {
                    "name": version_name,
                    "protocol": protocol,
                },
                "players": {
                    "online": online_players,
                    "max": max_players,
                    "sample": player_sample,
                },
                "description": description,
            });

            if let Some(contact) = contact.filter(|s| !s.is_empty()) {
                json["contact"] = Value::String(contact.to_owned());
            }

            if !favicon_png.is_empty() {
                let mut buf = "data:image/png;base64,".to_owned();
                BASE64_STANDARD.encode_string(favicon_png, &mut buf);
                json["favicon"] = Value::String(buf);
            }

            io.send_packet(&StatusResponseS2c {
                json: &json.to_string(),
            })
            .await?;
        }
        ServerListPing::Ignore => return Ok(()),
    }

    let PingRequestC2s { timestamp: payload } = io.recv_packet().await?;

    io.send_packet(&PongResponseS2c { timestamp: payload })
        .await?;

    Ok(())
}

/// Handle the login process and return the new client's data if successful.
async fn handle_login(
    shared: &SharedNetworkState,
    io: &mut PacketIo,
    remote_addr: SocketAddr,
    handshake: HandshakeData,
    registry_packets: Bytes,
) -> anyhow::Result<Option<(NewClientInfo, CleanupOnDrop)>> {
    if handshake.protocol_version != PROTOCOL_VERSION {
        io.send_packet(&LoginDisconnectS2c {
            // TODO: use correct translation key.
            reason: Cow::Owned(JsonText(
                format!("Mismatched Minecraft version (server is on {MINECRAFT_VERSION})")
                    .color(Color::RED),
            )),
        })
        .await?;

        return Ok(None);
    }

    let HelloC2s {
        username,
        .. // TODO: profile_id
    } = io.recv_packet().await?;

    let username = username.0.to_owned();

    let mut info = match shared.connection_mode() {
        ConnectionMode::Online { .. } => login_online(shared, io, remote_addr, username).await?,
        ConnectionMode::Offline => login_offline(remote_addr, username)?,
        ConnectionMode::BungeeCord => {
            login_bungeecord(remote_addr, &handshake.server_address, username)?
        }
        ConnectionMode::Velocity { secret } => {
            let Some(info) = login_velocity(io, username, secret).await? else {
                warn!(
                    "Rejected a connection from {remote_addr} without Velocity forwarding data. \
                     This may be a direct connection. \
                     It is recommended to configure your firewall to allow only the Velocity proxy to connect to this server."
                );
                return Ok(None);
            };
            info
        }
    };

    let compress = shared.0.threshold.0 >= 0;
    if compress {
        io.send_packet(&SetupCompressionS2c {
            threshold: shared.0.threshold.0.into(),
        })
        .await?;
    }

    let cleanup = match shared.0.callbacks.inner.login(shared, &info).await {
        Ok(f) => CleanupOnDrop(Some(f)),
        Err(reason) => {
            info!("disconnect at login: \"{reason}\"");
            io.send_packet(&LoginDisconnectS2c {
                reason: Cow::Owned(JsonText(reason)),
            })
            .await?;
            return Ok(None);
        }
    };

    io.send_packet(&LoginFinishedS2c {
        uuid: info.uuid,
        username: info.username.as_str().into(),
        properties: Bounded(Cow::Borrowed(&info.properties.0)),
        session_id: Uuid::new_v4(),
        options: ConnectionOptions::new().with_compression(compress),
    })
    .await?;

    let LoginAcknowledgedC2s {} = io.recv_packet().await?;
    if compress {
        io.set_compression(shared.0.threshold);
    }
    let client_info: ClientInformationC2s = io.recv_configuration().await?;

    info.view_distance = client_info.view_distance;
    info.locale = client_info.locale.0.to_owned();
    info.chat_mode = client_info.chat_mode;
    info.chat_colors = client_info.chat_colors;
    info.displayed_skin_parts = client_info.displayed_skin_parts;
    info.main_arm = client_info.main_arm;
    info.enable_text_filtering = client_info.enable_text_filtering;
    info.allow_server_listings = client_info.allow_server_listings;
    info.particle_mode = client_info.particle_mode;

    io.send_packet(&CustomPayloadS2c {
        channel: Ident::new("minecraft:brand").unwrap(),
        data: Bounded(RawBytes(&[&[0x07], "vanilla".as_bytes()].concat())),
    })
    .await?;

    io.send_packet(&UpdateEnabledFeaturesS2c {
        features: vec![ident!("minecraft:vanilla").into()],
    })
    .await?;

    io.send_packet(&SelectKnownPacksS2c {
        packs: vec![KnownPack {
            namespace: "minecraft".into(),
            id: "core".into(),
            version: MINECRAFT_VERSION.into(),
        }],
    })
    .await?;

    let _: SelectKnownPacksC2s = io.recv_configuration().await?;

    io.send_encoded_packets(&registry_packets).await?;
    let tags = shared
        .0
        .tags_packet
        .read()
        .unwrap()
        .clone()
        .context("configuration tags unavailable")?;
    io.send_encoded_packets(&tags).await?;

    io.send_packet(&FinishConfigurationS2c {}).await?;

    let _: FinishConfigurationC2s = io.recv_configuration().await?;

    Ok(Some((info, cleanup)))
}

/// Login procedure for online mode.
async fn login_online(
    shared: &SharedNetworkState,
    io: &mut PacketIo,
    remote_addr: SocketAddr,
    username: String,
) -> anyhow::Result<NewClientInfo> {
    let session = crate::session::negotiate(io, &username).await?;

    let url = shared
        .0
        .callbacks
        .inner
        .session_server(
            shared,
            username.as_str(),
            &session.auth_digest,
            &remote_addr.ip(),
        )
        .await;

    let resp = shared.0.http_client.get(url).send().await?;

    match resp.status() {
        StatusCode::OK => {}
        StatusCode::NO_CONTENT => {
            let reason =
                Text::translate(keys::MULTIPLAYER_DISCONNECT_UNVERIFIED_USERNAME, [], None);
            io.send_packet(&LoginDisconnectS2c {
                reason: Cow::Owned(JsonText(reason)),
            })
            .await?;
            bail!("session server could not verify username");
        }
        status => {
            bail!("session server GET request failed (status code {status})");
        }
    }

    #[derive(Deserialize)]
    struct GameProfile {
        id: Uuid,
        name: String,
        properties: Vec<Property>,
    }

    let profile: GameProfile = resp.json().await.context("parsing game profile")?;

    ensure!(profile.name == username, "usernames do not match");
    io.send_packet(&ApplyOptionsS2c {
        options: ConnectionOptions::new().with_encryption(true),
    })
    .await?;
    let _: OptionsAppliedC2s = io.recv_packet().await?;
    io.enable_encryption(&session);

    Ok(NewClientInfo {
        uuid: profile.id,
        username,
        ip: remote_addr.ip(),
        properties: Properties(profile.properties),
        view_distance: 0, // Will be changed later.
        locale: String::new(),
        chat_mode: Default::default(),
        chat_colors: false,
        displayed_skin_parts: Default::default(),
        main_arm: Default::default(),
        enable_text_filtering: false,
        allow_server_listings: false,
        particle_mode: Default::default(),
    })
}

fn offline_uuid(username: &str) -> anyhow::Result<Uuid> {
    Uuid::from_slice(&Sha256::digest(username)[..16]).map_err(Into::into)
}

/// Login procedure for offline mode.
fn login_offline(remote_addr: SocketAddr, username: String) -> anyhow::Result<NewClientInfo> {
    Ok(NewClientInfo {
        // Derive the client's UUID from a hash of their username.
        uuid: offline_uuid(username.as_str())?,
        username,
        properties: Default::default(),
        ip: remote_addr.ip(),
        view_distance: 0, // Will be changed later.
        locale: String::new(),
        chat_mode: Default::default(),
        chat_colors: false,
        displayed_skin_parts: Default::default(),
        main_arm: Default::default(),
        enable_text_filtering: false,
        allow_server_listings: false,
        particle_mode: Default::default(),
    })
}

/// Login procedure for `BungeeCord`.
fn login_bungeecord(
    remote_addr: SocketAddr,
    server_address: &str,
    username: String,
) -> anyhow::Result<NewClientInfo> {
    // Get data from server_address field of the handshake
    let data = server_address.split('\0').take(4).collect::<Vec<_>>();

    // Ip of player, only given if ip_forward on bungee is true
    let ip = match data.get(1) {
        Some(ip) => ip.parse()?,
        None => remote_addr.ip(),
    };

    // Uuid of player, only given if ip_forward on bungee is true
    let uuid = match data.get(2) {
        Some(uuid) => uuid.parse()?,
        None => offline_uuid(username.as_str())?,
    };

    // Read properties and get textures
    // Properties of player's game profile, only given if ip_forward and online_mode
    // on bungee both are true
    let properties: Vec<Property> = match data.get(3) {
        Some(properties) => serde_json::from_str(properties)
            .context("failed to parse BungeeCord player properties")?,
        None => vec![],
    };

    Ok(NewClientInfo {
        uuid,
        username,
        properties: Properties(properties),
        ip,
        view_distance: 0, // Will be changed later.
        locale: String::new(),
        chat_mode: Default::default(),
        chat_colors: false,
        displayed_skin_parts: Default::default(),
        main_arm: Default::default(),
        enable_text_filtering: false,
        allow_server_listings: false,
        particle_mode: Default::default(),
    })
}

/// Login procedure for Velocity.
async fn login_velocity(
    io: &mut PacketIo,
    username: String,
    velocity_secret: &str,
) -> anyhow::Result<Option<NewClientInfo>> {
    let message_id: i32 = 0;

    // Send Player Info Request into the Plugin Channel
    io.send_packet(&CustomQueryS2c {
        message_id: VarInt(message_id),
        channel: ident!("velocity:player_info").into(),
        data: RawBytes(&[VELOCITY_SUPPORTED_VERSION]).into(),
    })
    .await?;

    // Get Response
    let plugin_response: CustomQueryAnswerC2s = io.recv_packet().await?;

    ensure!(
        plugin_response.message_id.0 == message_id,
        "mismatched plugin response ID (got {}, expected {message_id})",
        plugin_response.message_id.0,
    );

    // A vanilla client connecting directly declines the forwarding request.
    let Some(Bounded(payload)) = plugin_response.data else {
        io.send_packet(&LoginDisconnectS2c {
            reason: Cow::Owned(JsonText(
                "Please connect through the server's proxy. Direct connections are disabled."
                    .color(Color::RED),
            )),
        })
        .await?;
        return Ok(None);
    };

    parse_velocity_player_info(payload.0, username, velocity_secret).map(Some)
}

fn parse_velocity_player_info(
    data: &[u8],
    username: String,
    velocity_secret: &str,
) -> anyhow::Result<NewClientInfo> {
    ensure!(data.len() >= 32, "invalid plugin response data length");
    let (signature, mut data_without_signature) = data.split_at(32);

    // Verify signature
    let mut mac = Hmac::<Sha256>::new_from_slice(velocity_secret.as_bytes())?;
    Mac::update(&mut mac, data_without_signature);
    mac.verify_slice(signature)?;

    // Velocity may select a lower version than the requested maximum.
    let version = VarInt::decode(&mut data_without_signature)
        .context("decoding Velocity forwarding version")?
        .0;
    ensure!(
        version == i32::from(VELOCITY_SUPPORTED_VERSION),
        "unsupported Velocity forwarding version {version}, expected {VELOCITY_SUPPORTED_VERSION}"
    );

    // Get client address
    let remote_addr = String::decode(&mut data_without_signature)?.parse()?;

    // Get UUID
    let uuid = Uuid::decode(&mut data_without_signature)?;

    // Get username and validate
    ensure!(
        username == <&str>::decode(&mut data_without_signature)?,
        "mismatched usernames"
    );

    // Read game profile properties
    let properties = Vec::<Property>::decode(&mut data_without_signature)
        .context("decoding velocity game profile properties")?;
    // The chat session is deferred, Velocity ends after the profile properties.
    ensure!(
        data_without_signature.is_empty(),
        "trailing Velocity forwarding data"
    );

    Ok(NewClientInfo {
        uuid,
        username,
        properties: Properties(properties),
        ip: remote_addr,
        view_distance: 0, // Will be changed later.
        locale: String::new(),
        chat_mode: Default::default(),
        chat_colors: false,
        displayed_skin_parts: Default::default(),
        main_arm: Default::default(),
        enable_text_filtering: false,
        allow_server_listings: false,
        particle_mode: Default::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login_state(mode: ConnectionMode) -> SharedNetworkState {
        use crate::{NetworkPlugin, NetworkSettings};
        use chunkedge_server::{ServerPlugin, ServerSettings};

        let threshold = CompressionThreshold(1);
        let mut app = bevy_app::App::new();
        app.insert_resource(ServerSettings {
            compression_threshold: threshold,
            ..Default::default()
        });
        app.insert_resource(NetworkSettings {
            connection_mode: mode,
            tokio_handle: Some(tokio::runtime::Handle::current()),
            ..Default::default()
        });
        app.add_plugins((ServerPlugin, NetworkPlugin));
        let shared = app.world().resource::<SharedNetworkState>();
        *shared.0.tags_packet.write().unwrap() = Some(Bytes::new());

        shared.clone()
    }

    async fn buffered_login(
        shared: &SharedNetworkState,
        address: &str,
    ) -> anyhow::Result<PacketIo> {
        // Queue one read explicitly so TCP segmentation cannot hide a framing error.
        let mut client = PacketEncoder::new();
        client.append_packet(&IntentionC2s {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: Bounded(address),
            server_port: 25565,
            intent: HandShakeIntent::Login,
        })?;
        client.append_packet(&HelloC2s {
            username: Bounded("Tester"),
            profile_id: Uuid::nil(),
        })?;
        client.append_packet(&LoginAcknowledgedC2s)?;
        client.set_compression(shared.0.threshold);
        client.append_packet(&ClientInformationC2s {
            locale: Bounded("en_us"),
            view_distance: 12,
            chat_mode: Default::default(),
            chat_colors: true,
            displayed_skin_parts: Default::default(),
            main_arm: Default::default(),
            enable_text_filtering: false,
            allow_server_listings: true,
            particle_mode: Default::default(),
        })?;
        client.append_packet(&SelectKnownPacksC2s {
            packs: Bounded(vec![]),
        })?;
        client.append_packet(&FinishConfigurationC2s)?;
        let mut decoder = PacketDecoder::new();
        decoder.queue_bytes(client.take()?);

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let peer = TcpStream::connect(listener.local_addr()?).await?;
        let (stream, addr) = listener.accept().await?;
        let io = PacketIo::new(stream, PacketEncoder::new(), decoder);
        tokio::time::timeout(
            Duration::from_secs(5),
            handle_handshake(shared.clone(), io, addr, Bytes::new()),
        )
        .await??;
        Ok(PacketIo::new(
            peer,
            PacketEncoder::new(),
            PacketDecoder::new(),
        ))
    }

    #[tokio::test]
    async fn login_acknowledgement_and_compressed_configuration_share_a_buffer()
    -> anyhow::Result<()> {
        let shared = login_state(ConnectionMode::Offline);
        let _peer = buffered_login(&shared, "localhost").await?;
        let info = shared.0.new_clients_recv.try_recv()?;
        assert_eq!(info.locale, "en_us");
        assert_eq!(info.view_distance, 12);
        Ok(())
    }

    #[tokio::test]
    async fn invalid_profile_cannot_reach_the_shared_player_list() -> anyhow::Result<()> {
        let shared = login_state(ConnectionMode::BungeeCord);
        let property = Property {
            name: "key".to_owned(),
            value: "value".to_owned(),
            signature: None,
        };
        let address = |count| {
            let properties = serde_json::to_string(&vec![property.clone(); count]).unwrap();
            format!("localhost\x00127.0.0.1\0{}\0{properties}", Uuid::new_v4())
        };

        let mut peer = buffered_login(&shared, &address(16)).await?;
        peer.recv_packet::<SetupCompressionS2c>().await?;
        let profile = peer.recv_packet::<LoginFinishedS2c>().await?;
        assert_eq!(profile.properties.0.as_ref(), vec![property.clone(); 16]);
        let mut existing = shared.0.new_clients_recv.try_recv()?;

        let Err(err) = buffered_login(&shared, &address(17)).await else {
            panic!("accepted an oversized profile");
        };
        assert!(err.is::<chunkedge_binary::BoundExceeded>(), "{err:#}");
        assert!(shared.0.new_clients_recv.is_empty());
        assert_eq!(
            shared
                .player_count()
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert!(existing.conn.try_recv()?.is_none());
        Ok(())
    }

    #[test]
    fn configuration_preserves_custom_registry_entries_and_ids() -> anyhow::Result<()> {
        use chunkedge_protocol::packets::configuration::UpdateTagsS2c;
        use chunkedge_server::registry::{RegistryPlugin, StartupCodec, TagsRegistry};
        use chunkedge_server::{ServerPlugin, ServerSettings};
        for threshold in [CompressionThreshold(-1), CompressionThreshold(256)] {
            let mut app = bevy_app::App::new();
            app.insert_resource(ServerSettings {
                compression_threshold: threshold,
                ..Default::default()
            });
            app.add_plugins((ServerPlugin, RegistryPlugin));
            let mut setup = app.world_mut().resource_mut::<StartupCodec>();
            let songs = setup.registry_mut(ident!("jukebox_song"));
            let mut custom = songs[0].clone();
            custom.name = ident!("test:song").into();
            songs.insert(1, custom);
            app.update();
            let codec = app.world().resource::<RegistryCodec>();
            let tags = app.world().resource::<TagsRegistry>();
            let packets = encode_registry_packets(codec, threshold)?;
            let mut decoder = PacketDecoder::new();
            decoder.set_compression(threshold);
            decoder.queue_slice(&packets);
            decoder.queue_slice(tags.configuration_packet()?);

            let mut song_id = None;
            for (id, entries) in codec.registries() {
                let frame = decoder.try_next_packet()?.unwrap();
                let packet: RegistryDataS2c = frame.decode()?;
                if packet.id.as_str() == "minecraft:jukebox_song" {
                    song_id = packet
                        .entries
                        .iter()
                        .position(|(name, _)| name.as_str() == "test:song");
                }
                assert_eq!(packet.id.as_str(), id.as_str());
                assert_eq!(packet.entries.len(), entries.len());
                for ((name, data), entry) in packet.entries.iter().zip(entries) {
                    assert_eq!(name.as_str(), entry.name.as_str());
                    assert_eq!(data.as_ref(), Some(&entry.element));
                }
            }

            assert_eq!(song_id, Some(1));

            let frame = decoder.try_next_packet()?.unwrap();
            let packet: UpdateTagsS2c = frame.decode()?;
            assert_eq!(packet.groups.as_ref(), &tags.registries);
            assert!(decoder.try_next_packet()?.is_none());
        }
        Ok(())
    }

    fn velocity_payload() -> Vec<u8> {
        // Velocity 4.4.1 PlayerDataForwarding.createForwardingData for Minecraft 26.4.
        data_encoding::HEXLOWER
            .decode(
                concat!(
                    "acfad3dbffebcfd91254f6f33fac37f385ebb4d4f9f1324770c95bd59a0722ca",
                    "04093139322e302e322e310000000000000000000000000000002a06546573746572",
                    "010874657874757265730576616c75650103736967"
                )
                .as_bytes(),
            )
            .unwrap()
    }

    #[test]
    fn velocity_forwarding_v4() {
        let payload = velocity_payload();
        let info = parse_velocity_player_info(&payload, "Tester".into(), "test").unwrap();
        assert_eq!(info.ip, std::net::Ipv4Addr::new(192, 0, 2, 1));
        assert_eq!(info.uuid, Uuid::from_u128(42));
        assert_eq!(
            info.properties.0,
            [Property {
                name: "textures".into(),
                value: "value".into(),
                signature: Some("sig".into()),
            }]
        );
    }

    #[test]
    fn velocity_rejects_other_forwarding_versions() {
        for version in [1, 2, 3, 5] {
            let mut payload = velocity_payload();
            let (signature, data) = payload.split_at_mut(32);
            data[0] = version;
            let mut mac = Hmac::<Sha256>::new_from_slice(b"test").unwrap();
            Mac::update(&mut mac, data);
            signature.copy_from_slice(&mac.finalize().into_bytes());
            assert!(parse_velocity_player_info(&payload, "Tester".into(), "test").is_err());
        }
    }
}
