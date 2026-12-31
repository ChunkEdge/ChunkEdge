use std::io::{self, ErrorKind};
use std::net::SocketAddr;

use anyhow::bail;
use chunkedge_protocol::movement_flags::MovementFlags;
use chunkedge_protocol::packets::configuration as config;
use chunkedge_protocol::packets::handshake::IntentionC2s;
use chunkedge_protocol::packets::handshake::intention_c2s::HandShakeIntent;
use chunkedge_protocol::packets::login::{
    ApplyOptionsS2c, HelloC2s, KeyS2c, LoginAcknowledgedC2s, LoginFinishedS2c, OptionsAppliedC2s,
    SetupCompressionS2c,
};
use chunkedge_protocol::packets::play::{
    AcceptTeleportationC2s, KeepAliveC2s, KeepAliveS2c, MovePlayerPosC2s, PlayerPositionS2c,
};
use chunkedge_protocol::{
    CompressionThreshold, PROTOCOL_VERSION, Packet, PacketDecoder, PacketEncoder, VarInt,
};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use uuid::Uuid;

pub struct SessionParams<'a> {
    pub socket_addr: SocketAddr,
    pub session_name: &'a str,
    pub read_buffer_size: usize,
}

pub async fn make_session(params: &SessionParams<'_>) -> anyhow::Result<()> {
    let sock_addr = params.socket_addr;
    let sess_name = params.session_name;
    let rb_size = params.read_buffer_size;

    let mut conn = match TcpStream::connect(sock_addr).await {
        Ok(conn) => {
            println!("{sess_name} connected");
            conn
        }
        Err(err) => {
            eprintln!("{sess_name} connection failed");
            return Err(err.into());
        }
    };

    conn.set_nodelay(true)?;

    let mut dec = PacketDecoder::new();
    let mut enc = PacketEncoder::new();

    let server_addr_str = sock_addr.ip().to_string();

    let handshake_pkt = IntentionC2s {
        protocol_version: VarInt(PROTOCOL_VERSION),
        server_address: server_addr_str.as_str().into(),
        server_port: sock_addr.port(),
        intent: HandShakeIntent::Login,
    };

    enc.append_packet(&handshake_pkt)?;

    enc.append_packet(&HelloC2s {
        username: sess_name.into(),
        profile_id: Uuid::new_v4(),
    })?;

    let write_buf = enc.take()?;
    conn.write_all(&write_buf).await?;

    let mut threshold = CompressionThreshold::DEFAULT;
    let mut configuring = false;
    'login: loop {
        dec.reserve(rb_size);

        let mut read_buf = dec.take_capacity();

        conn.readable().await?;

        match conn.try_read_buf(&mut read_buf) {
            Ok(0) => return Err(io::Error::from(ErrorKind::UnexpectedEof).into()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => (),
        };

        dec.queue_bytes(read_buf);

        while let Some(frame) = dec.try_next_packet()? {
            if configuring {
                match frame.id {
                    config::SelectKnownPacksS2c::ID => {
                        enc.append_packet(&config::SelectKnownPacksC2s {
                            packs: Default::default(),
                        })?;
                        conn.write_all(&enc.take()?).await?;
                    }
                    config::FinishConfigurationS2c::ID => {
                        enc.append_packet(&config::FinishConfigurationC2s)?;
                        conn.write_all(&enc.take()?).await?;
                        break 'login;
                    }
                    _ => (),
                }
                continue;
            }

            let options = match frame.id {
                SetupCompressionS2c::ID => {
                    threshold =
                        CompressionThreshold(frame.decode::<SetupCompressionS2c>()?.threshold.0);
                    continue;
                }
                ApplyOptionsS2c::ID => {
                    enc.append_packet(&OptionsAppliedC2s)?;
                    frame.decode::<ApplyOptionsS2c>()?.options
                }
                LoginFinishedS2c::ID => {
                    configuring = true;
                    enc.append_packet(&LoginAcknowledgedC2s)?;
                    frame.decode::<LoginFinishedS2c>()?.options
                }
                KeyS2c::ID => bail!("encryption not implemented"),
                _ => continue,
            };
            conn.write_all(&enc.take()?).await?;
            if options.compression() {
                dec.set_compression(threshold);
                enc.set_compression(threshold);
            }
            if configuring {
                enc.append_packet(&config::ClientInformationC2s {
                    locale: "en_us".into(),
                    view_distance: 8,
                    chat_mode: Default::default(),
                    chat_colors: true,
                    displayed_skin_parts: Default::default(),
                    main_arm: Default::default(),
                    enable_text_filtering: false,
                    allow_server_listings: true,
                    particle_mode: Default::default(),
                })?;
                conn.write_all(&enc.take()?).await?;
            }
        }
    }

    println!("{sess_name} logged in");

    loop {
        while let Some(frame) = dec.try_next_packet()? {
            match frame.id {
                KeepAliveS2c::ID => {
                    let packet: KeepAliveS2c = frame.decode()?;
                    enc.clear();

                    enc.append_packet(&KeepAliveC2s { id: packet.id })?;
                    conn.write_all(&enc.take()?).await?;
                }

                PlayerPositionS2c::ID => {
                    let packet: PlayerPositionS2c = frame.decode()?;
                    enc.clear();

                    enc.append_packet(&AcceptTeleportationC2s {
                        teleport_id: packet.teleport_id,
                        position: packet.position,
                        yaw: packet.yaw,
                        pitch: packet.pitch,
                    })?;

                    enc.append_packet(&MovePlayerPosC2s {
                        position: packet.position,
                        flags: MovementFlags::new().with_on_ground(true),
                    })?;

                    conn.write_all(&enc.take()?).await?;
                }
                _ => (),
            }
        }

        dec.reserve(rb_size);

        let mut read_buf = dec.take_capacity();

        conn.readable().await?;

        match conn.try_read_buf(&mut read_buf) {
            Ok(0) => return Err(io::Error::from(ErrorKind::UnexpectedEof).into()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => (),
        };

        dec.queue_bytes(read_buf);
    }
}
