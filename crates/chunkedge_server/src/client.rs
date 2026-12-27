use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use bevy_ecs::query::QueryData;
use bevy_ecs::system::Command;
use byteorder::{NativeEndian, ReadBytesExt};
use bytes::{Bytes, BytesMut};
use chunkedge_binary::Encode;
use chunkedge_entity::attributes::{EntityAttributes, TrackedEntityAttributes};
use chunkedge_entity::avatar::{PlayerMainHand as TrackedMainArm, PlayerModeCustomisation};
use chunkedge_entity::living::Health;
use chunkedge_entity::player::{Food, PlayerEntity, Saturation};
use chunkedge_entity::tracked_data::TrackedData;
use chunkedge_entity::{
    ClearEntityChangesSet, EntityId, EntityLayerId, EntityManager, EntityStatus, OldPosition,
    Position,
};
use chunkedge_entity::{HumanoidArm, query::EntityInitQuery};
use chunkedge_math::{DVec3, Vec3};
use chunkedge_protocol::encode::{PacketEncoder, PacketTooLarge, WritePacket};
use chunkedge_protocol::packets::configuration::client_information_c2s::ParticleMode;
use chunkedge_protocol::packets::play::chunks_biomes_s2c::ChunkBiome;
use chunkedge_protocol::packets::play::client_information_c2s::{
    ChatMode, DisplayedSkinParts, MainArm,
};
use chunkedge_protocol::packets::play::game_event_s2c::GameEventKind;
use chunkedge_protocol::packets::play::level_particles_s2c::Particle;
use chunkedge_protocol::packets::play::{
    ChunksBiomesS2c, DisconnectS2c, EntityEventS2c, ForgetLevelChunkS2c, GameEventS2c,
    LevelParticlesS2c, PlayerCombatKillS2c, RemoveEntitiesS2c, SetChunkCacheCenterS2c,
    SetChunkCacheRadiusS2c, SetEntityDataS2c, SetEntityMotionS2c, SetHealthS2c, SoundS2c,
    UpdateAttributesS2c,
};
use chunkedge_protocol::profile::Property;
use chunkedge_protocol::sound::{Sound, SoundCategory, SoundDirect, SoundId};
use chunkedge_protocol::text::{IntoText, Text};
use chunkedge_protocol::{BlockPos, ChunkPos, GameMode, IntoTextComponent, Packet, VarInt};
use chunkedge_registry::{RegistrySet, TagsRegistry};
use chunkedge_server_common::{Despawned, UniqueId};
use derive_more::{Deref, DerefMut, From, Into};
use tracing::warn;
use uuid::Uuid;

use crate::ChunkView;
use crate::layer::{ChunkLayer, EntityLayer, UpdateLayersPostClientSet, UpdateLayersPreClientSet};

pub struct ClientPlugin;

/// The [`SystemSet`] in [`PostUpdate`] where clients have their packet buffer
/// flushed. Any system that writes packets to clients should happen _before_
/// this. Otherwise, the data will arrive one tick late.
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct FlushPacketsSet;

/// The [`SystemSet`] in [`PreUpdate`] where new clients should be
/// spawned. Systems that need to perform initialization work on clients before
/// users get access to it should run _after_ this set.
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct SpawnClientsSet;

/// The system set where various facets of the client are updated. Systems that
/// modify layers should run _before_ this.
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct UpdateClientsSet;

impl Plugin for ClientPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            PostUpdate,
            (
                (
                    crate::spawn::initial_join.after(RegistrySet),
                    update_tags.after(RegistrySet),
                    update_chunk_load_dist,
                    handle_layer_messages.after(update_chunk_load_dist),
                    update_view_and_layers
                        .after(crate::spawn::initial_join)
                        .after(handle_layer_messages),
                    crate::spawn::update_respawn_position.after(update_view_and_layers),
                    crate::spawn::respawn.before(update_view_and_layers),
                    update_old_view_dist.after(update_view_and_layers),
                    update_game_mode,
                    update_food_saturation_health,
                    update_tracked_data,
                    init_tracked_data,
                    update_tracked_attributes,
                    init_tracked_attributes,
                )
                    .in_set(UpdateClientsSet),
                flush_packets.in_set(FlushPacketsSet),
            ),
        )
        .configure_sets(PreUpdate, SpawnClientsSet)
        .configure_sets(
            PostUpdate,
            (
                UpdateClientsSet
                    .after(UpdateLayersPreClientSet)
                    .before(UpdateLayersPostClientSet)
                    .before(FlushPacketsSet),
                ClearEntityChangesSet.after(UpdateClientsSet),
                FlushPacketsSet,
            ),
        )
        .add_message::<LoadEntityForClientMessage>()
        .add_message::<UnloadEntityForClientMessage>();
    }
}

/// The bundle of components needed for clients to function. All components are
/// required unless otherwise stated.
#[derive(Bundle)]
pub struct ClientBundle {
    pub marker: ClientMarker,
    pub entity_id: EntityId,
    pub client: Client,
    pub settings: crate::client_settings::ClientSettings,
    pub entity_remove_buf: EntityRemoveBuf,
    pub username: Username,
    pub ip: Ip,
    pub properties: Properties,
    pub respawn_pos: crate::spawn::RespawnPosition,
    pub op_level: crate::op_level::OpLevel,
    pub action_sequence: crate::action::ActionSequence,
    pub view_distance: ViewDistance,
    pub old_view_distance: OldViewDistance,
    pub visible_chunk_layer: VisibleChunkLayer,
    pub old_visible_chunk_layer: OldVisibleChunkLayer,
    pub visible_entity_layers: VisibleEntityLayers,
    pub old_visible_entity_layers: OldVisibleEntityLayers,
    pub keepalive_state: crate::keepalive::KeepaliveState,
    pub ping: crate::keepalive::Ping,
    pub teleport_state: crate::teleport::TeleportState,
    pub game_mode: GameMode,
    pub prev_game_mode: crate::spawn::PrevGameMode,
    pub death_location: crate::spawn::DeathLocation,
    pub is_hardcore: crate::spawn::IsHardcore,
    pub reduced_debug_info: crate::spawn::ReducedDebugInfo,
    pub has_respawn_screen: crate::spawn::HasRespawnScreen,
    pub is_flat: crate::spawn::IsFlat,
    pub portal_cooldown: crate::spawn::PortalCooldown,
    pub flying_speed: crate::abilities::FlyingSpeed,
    pub fov_modifier: crate::abilities::FovModifier,
    pub player_abilities_flags: crate::abilities::PlayerAbilitiesFlags,
    pub player: PlayerEntity,
    pub uuid: UniqueId,
    pub layer: EntityLayerId,
    pub player_model_parts: PlayerModeCustomisation,
    pub main_arm: TrackedMainArm,
}

impl ClientBundle {
    /// Allocates the player's protocol ID before any packets reference it.
    pub fn new(args: ClientBundleArgs, entities: &mut EntityManager) -> Self {
        let entity_id = entities.next_id();
        Self {
            entity_id,
            marker: ClientMarker,
            client: Client {
                conn: args.conn,
                enc: args.enc,
                oversized_packet: None,
                entity_id,
                online_mode: args.online_mode,
                viewed_chunks: HashMap::new(),
            },
            settings: crate::client_settings::ClientSettings {
                locale: args.locale.into_boxed_str(),
                chat_mode: args.chat_mode,
                chat_colors: args.chat_colors,
                enable_text_filtering: args.enable_text_filtering,
                allow_server_listings: args.allow_server_listings,
                particle_mode: args.particle_mode,
            },
            entity_remove_buf: Default::default(),
            username: Username(args.username),
            ip: Ip(args.ip),
            properties: Properties(args.properties),
            respawn_pos: Default::default(),
            op_level: Default::default(),
            action_sequence: Default::default(),
            view_distance: ViewDistance(args.view_distance),
            old_view_distance: OldViewDistance(2),
            visible_chunk_layer: Default::default(),
            old_visible_chunk_layer: OldVisibleChunkLayer(Entity::PLACEHOLDER),
            visible_entity_layers: Default::default(),
            old_visible_entity_layers: OldVisibleEntityLayers(BTreeSet::new()),
            keepalive_state: crate::keepalive::KeepaliveState::new(),
            ping: Default::default(),
            teleport_state: crate::teleport::TeleportState::new(),
            game_mode: GameMode::default(),
            prev_game_mode: Default::default(),
            death_location: Default::default(),
            is_hardcore: Default::default(),
            is_flat: Default::default(),
            has_respawn_screen: Default::default(),
            reduced_debug_info: Default::default(),
            portal_cooldown: Default::default(),
            flying_speed: Default::default(),
            fov_modifier: Default::default(),
            player_abilities_flags: Default::default(),
            player: PlayerEntity,
            uuid: UniqueId(args.uuid),
            layer: Default::default(),
            player_model_parts: PlayerModeCustomisation(u8::from(args.displayed_skin_parts) as i8),
            main_arm: TrackedMainArm(map_main_arm(args.main_arm)),
        }
    }
}

/// Arguments for [`ClientBundle::new`].
pub struct ClientBundleArgs {
    /// Whether the connection uses direct online-mode authentication.
    /// Set to false for offline and proxy-forwarded connections.
    pub online_mode: bool,
    /// The username for the client.
    pub username: String,
    /// UUID of the client.
    pub uuid: Uuid,
    /// IP address of the client.
    pub ip: IpAddr,
    /// Properties of this client from the game profile.
    pub properties: Vec<Property>,
    /// The abstract socket connection.
    pub conn: Box<dyn ClientConnection>,
    /// The view distance of the client.
    pub view_distance: u8,
    /// Client locale from the configuration phase.
    pub locale: String,
    pub chat_mode: ChatMode,
    pub chat_colors: bool,
    pub displayed_skin_parts: DisplayedSkinParts,
    pub main_arm: MainArm,
    pub enable_text_filtering: bool,
    pub allow_server_listings: bool,
    pub particle_mode: ParticleMode,
    /// The packet encoder to use. This should be in sync with [`Self::conn`].
    pub enc: PacketEncoder,
}

/// Marker [`Component`] for client entities. This component should exist even
/// if the client is disconnected.
#[derive(Component, Copy, Clone)]
pub struct ClientMarker;

/// The main client component. Contains the underlying network connection and
/// packet buffer.
///
/// The component is removed when the client is disconnected. You are allowed to
/// remove the component yourself.
#[derive(Component)]
#[require(crate::client_command::LastPlayerInput)]
pub struct Client {
    conn: Box<dyn ClientConnection>,
    viewed_chunks: HashMap<(Entity, ChunkPos), Arc<()>>,
    pub(crate) online_mode: bool,
    enc: PacketEncoder,
    oversized_packet: Option<PacketTooLarge>,
    /// Copy of the client's [`EntityId`] component, allocated at construction, so
    /// methods on `Client` can address packets to the client's own entity.
    pub(crate) entity_id: EntityId,
}

/// Represents the bidirectional packet channel between the server and a client
/// in the "play" state.
pub trait ClientConnection: Send + Sync + 'static {
    /// Sends encoded clientbound packet data. This function must not block and
    /// the data should be sent as soon as possible. Implementations must retain
    /// unsent bytes in order when the transport is temporarily full.
    ///
    /// Called every tick, including with an empty buffer, to retry pending data.
    fn try_send(&mut self, bytes: BytesMut) -> anyhow::Result<()>;
    /// Sends the last bytes before the connection is dropped. Queued bytes must
    /// reach the socket before these bytes, including when the writer is busy.
    fn send_final(&mut self, bytes: BytesMut) -> anyhow::Result<()> {
        self.try_send(bytes)
    }
    /// Receives the next pending serverbound packet. This must return
    /// immediately without blocking.
    fn try_recv(&mut self) -> anyhow::Result<Option<ReceivedPacket>>;
    /// The number of pending packets waiting to be received via
    /// [`Self::try_recv`].
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Debug)]
pub struct ReceivedPacket {
    /// The moment in time this packet arrived. This is _not_ the instant this
    /// packet was returned from [`ClientConnection::try_recv`].
    pub timestamp: Instant,
    /// This packet's ID.
    pub id: i32,
    /// The content of the packet, excluding the leading varint packet ID.
    pub body: Bytes,
}

impl Drop for Client {
    fn drop(&mut self) {
        _ = self.flush_packets();
    }
}

/// Writes packets into this client's packet buffer. The buffer is flushed at
/// the end of the tick.
impl WritePacket for Client {
    fn write_packet<P: Packet + Encode>(&mut self, packet: &P) {
        // The flush system reports size errors together with the affected client.
        if self.oversized_packet.is_none()
            && let Err(err) = self.write_packet_fallible(packet)
            && !err.is::<PacketTooLarge>()
        {
            warn!("Failed to write packet '{}': {err:#}", P::NAME);
        }
    }

    fn write_packet_fallible<P>(&mut self, packet: &P) -> anyhow::Result<()>
    where
        P: Packet + Encode,
    {
        if let Some(err) = self.oversized_packet {
            return Err(err.into());
        }
        let result = self.enc.append_packet(packet);
        self.check_packet_size(result)
    }

    fn write_packet_bytes(&mut self, bytes: &[u8]) {
        if self.oversized_packet.is_none() {
            self.enc.write_packet_bytes(bytes);
        }
    }
}

impl Client {
    pub(crate) fn prepend_packet<P: Packet + Encode>(&mut self, packet: &P) -> anyhow::Result<()> {
        if let Some(err) = self.oversized_packet {
            return Err(err.into());
        }
        let result = self.enc.prepend_packet(packet);
        self.check_packet_size(result)
    }

    fn check_packet_size(&mut self, result: anyhow::Result<()>) -> anyhow::Result<()> {
        if let Err(err) = &result
            && let Some(size) = err.downcast_ref::<PacketTooLarge>()
        {
            self.oversized_packet = Some(*size);
            self.enc
                .append_packet(&PacketTooLarge::disconnect_packet())?;
        }
        result
    }

    pub fn connection(&self) -> &dyn ClientConnection {
        self.conn.as_ref()
    }

    pub fn connection_mut(&mut self) -> &mut dyn ClientConnection {
        self.conn.as_mut()
    }

    /// Queues newly encoded packets and retries pending output on the connection.
    ///
    /// This is called automatically at the end of the tick and when the client
    /// is dropped. Unless you're in a hurry, there's usually no reason to
    /// call this method yourself.
    ///
    /// Temporary backpressure may leave bytes pending for a later tick. Returns
    /// an error if the connection failed, its pending-output limit was exceeded,
    /// or the client was disconnected for an oversized packet.
    pub fn flush_packets(&mut self) -> anyhow::Result<()> {
        if let Some(size) = self.oversized_packet {
            let bytes = self.enc.take();
            if !bytes.is_empty() {
                self.conn.send_final(bytes)?;
            }
            return Err(size.into());
        }
        self.conn.try_send(self.enc.take())
    }

    /// Kills the client and shows `message` on the death screen. If an entity
    /// killed the player, you should supply it as `killer`.
    pub fn kill<'a, M: IntoText<'a>>(&mut self, message: M) {
        self.write_packet(&PlayerCombatKillS2c {
            player_id: VarInt(self.entity_id.get()),
            message: message.into_cow_text_component(),
        });
    }

    /// Respawns client. Optionally can roll the credits before respawning.
    pub fn win_game(&mut self, show_credits: bool) {
        self.write_packet(&GameEventS2c {
            kind: GameEventKind::WinGame,
            value: if show_credits { 1.0 } else { 0.0 },
        });
    }

    /// Puts a particle effect at the given position, only for this client.
    #[allow(clippy::too_many_arguments)]
    pub fn play_particle<P, O>(
        &mut self,
        particle: &Particle,
        long_distance: bool,
        always_visible: bool,
        position: P,
        offset: O,
        max_speed: f32,
        count: i32,
    ) where
        P: Into<DVec3>,
        O: Into<Vec3>,
    {
        self.write_packet(&LevelParticlesS2c {
            long_distance,
            always_visible,
            particle: particle.clone(),
            position: position.into(),
            offset: offset.into(),
            max_speed: chunkedge_math::Vec3::splat(max_speed),
            count: chunkedge_protocol::VarInt(count),
            randomization: Default::default(),
        })
    }

    /// Plays a sound effect at the given position, only for this client.
    pub fn play_sound<P: Into<DVec3>>(
        &mut self,
        sound: Sound,
        category: SoundCategory,
        position: P,
        volume: f32,
        pitch: f32,
    ) {
        let position = position.into();

        self.write_packet(&SoundS2c {
            id: SoundId::Inline(SoundDirect {
                id: sound.to_ident().into(),
                range: None,
            }),
            category,
            position: (position * 8.0).as_ivec3(),
            volume,
            pitch,
            seed: rand::random(),
        });
    }

    /// Sets the client's velocity in blocks per tick.
    pub fn set_velocity<V: Into<DVec3>>(&mut self, velocity: V) {
        self.write_packet(&SetEntityMotionS2c {
            entity_id: VarInt(self.entity_id.get()),
            velocity: velocity.into(),
        });
    }

    /// Triggers an [`EntityStatus`].
    ///
    /// The status is only visible to this client.
    pub fn trigger_status(&mut self, status: EntityStatus) {
        self.write_packet(&EntityEventS2c {
            entity_id: self.entity_id.get(),
            entity_status: status as u8,
        });
    }
}

/// A [`Command`] to disconnect a [`Client`] with a displayed reason.
#[derive(Clone, PartialEq, Debug)]
pub struct DisconnectClient {
    pub client: Entity,
    pub reason: Text,
}

impl Command for DisconnectClient {
    type Out = ();

    fn apply(self, world: &mut World) {
        if let Ok(mut entity) = world.get_entity_mut(self.client)
            && let Some(mut client) = entity.get_mut::<Client>()
        {
            client.write_packet(&DisconnectS2c {
                reason: self.reason.into_cow_text_component(),
            });

            // Despawned will be removed at the end of the tick, this way, the packets have
            // time to be sent.
            entity.insert(Despawned);
        }
    }
}

/// Contains a list of Minecraft entities that need to be despawned. Entity IDs
/// in this list will be despawned all at once at the end of the tick.
///
/// You should not need to use this directly under normal circumstances.
#[derive(Component, Default, Debug)]
pub struct EntityRemoveBuf(Vec<VarInt>);

impl EntityRemoveBuf {
    pub fn push(&mut self, entity_id: i32) {
        debug_assert!(
            entity_id != 0,
            "removing entity with protocol ID 0 (which means unassigned)"
        );

        self.0.push(VarInt(entity_id));
    }

    /// Sends the entity remove packet and clears the buffer. Does nothing if
    /// the buffer is empty.
    pub fn send_and_clear<W: WritePacket>(&mut self, mut w: W) {
        if !self.0.is_empty() {
            w.write_packet(&RemoveEntitiesS2c {
                entity_ids: Cow::Borrowed(&self.0),
            });

            self.0.clear();
        }
    }
}

#[derive(Component, Clone, PartialEq, Eq, Default, Debug, Deref)]
pub struct Username(pub String);

impl fmt::Display for Username {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Player properties from the game profile.
#[derive(Component, Clone, PartialEq, Eq, Default, Debug, Deref, DerefMut, From, Into)]
pub struct Properties(pub Vec<Property>);

impl Properties {
    /// Finds the property with the name "textures".
    pub fn textures(&self) -> Option<&Property> {
        self.0.iter().find(|p| p.name == "textures")
    }

    /// Finds the property with the name "textures" mutably.
    pub fn textures_mut(&mut self) -> Option<&mut Property> {
        self.0.iter_mut().find(|p| p.name == "textures")
    }

    /// Returns the value of the "textures" property. It's a base64-encoded
    /// JSON string that contains the skin and cape URLs.
    pub fn skin(&self) -> Option<&str> {
        self.textures().map(|p| p.value.as_str())
    }

    /// Sets the value of the "textures" property, or adds it if it does not
    /// exist. Can be used for custom skins on player entities.
    ///
    /// `signature` is the Yggdrasil signature for the texture data. It is
    /// required if you want the skin to show up on vanilla Notchian
    /// clients. You can't sign skins yourself, so you'll have to get it from
    /// Mojang.
    pub fn set_skin<Sk: Into<String>, Si: Into<String>>(&mut self, skin: Sk, signature: Si) {
        if let Some(prop) = self.textures_mut() {
            prop.value = skin.into();
            prop.signature = Some(signature.into());
        } else {
            self.0.push(Property {
                name: "textures".to_owned(),
                value: skin.into(),
                signature: Some(signature.into()),
            });
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PropertyValue {
    pub value: String,
    pub signature: Option<String>,
}

#[derive(Component, Clone, PartialEq, Eq, Debug, Deref)]
pub struct Ip(pub IpAddr);

#[derive(Component, Clone, PartialEq, Eq, Debug, Deref)]
pub struct ViewDistance(u8);

impl ViewDistance {
    pub fn new(dist: u8) -> Self {
        let mut new = Self(0);
        new.set(dist);
        new
    }

    pub fn get(&self) -> u8 {
        self.0
    }

    /// `dist` is clamped to `2..=32`.
    pub fn set(&mut self, dist: u8) {
        self.0 = dist.clamp(2, 32);
    }
}

impl Default for ViewDistance {
    fn default() -> Self {
        Self(2)
    }
}

/// The [`ViewDistance`] at the end of the previous tick. Automatically updated
/// as [`ViewDistance`] is changed.
#[derive(Component, Clone, PartialEq, Eq, Default, Debug, Deref)]
pub struct OldViewDistance(u8);

impl OldViewDistance {
    pub fn get(&self) -> u8 {
        self.0
    }
}

#[derive(QueryData, Copy, Clone, Debug)]
pub struct View {
    pub pos: &'static Position,
    pub view_dist: &'static ViewDistance,
}

impl ViewItem<'_, '_> {
    pub fn get(&self) -> ChunkView {
        ChunkView::new(self.pos.0.into(), self.view_dist.0)
    }
}

#[derive(QueryData, Copy, Clone, Debug)]
pub struct OldView {
    pub old_pos: &'static OldPosition,
    pub old_view_dist: &'static OldViewDistance,
}

impl OldViewItem<'_, '_> {
    pub fn get(&self) -> ChunkView {
        ChunkView::new(self.old_pos.get().into(), self.old_view_dist.0)
    }
}

/// A [`Component`] containing a handle to the [`ChunkLayer`] a client can
/// see.
///
/// A client can only see one chunk layer at a time. Mutating this component
/// will cause the client to respawn in the new chunk layer.
#[derive(Component, Copy, Clone, PartialEq, Eq, Debug, Deref, DerefMut)]
pub struct VisibleChunkLayer(pub Entity);

impl Default for VisibleChunkLayer {
    fn default() -> Self {
        Self(Entity::PLACEHOLDER)
    }
}

/// The value of [`VisibleChunkLayer`] from the end of the previous tick.
#[derive(Component, PartialEq, Eq, Debug, Deref)]
pub struct OldVisibleChunkLayer(Entity);

impl OldVisibleChunkLayer {
    pub fn get(&self) -> Entity {
        self.0
    }
}

/// A [`Component`] containing the set of [`EntityLayer`]s a client can see.
/// All Minecraft entities from all layers in this set are potentially visible
/// to the client.
///
/// This set can be mutated at any time to change which entity layers are
/// visible to the client. [`Despawned`] entity layers are automatically
/// removed.
#[derive(Component, Default, Debug)]
pub struct VisibleEntityLayers(pub BTreeSet<Entity>);

/// The value of [`VisibleEntityLayers`] from the end of the previous tick.
#[derive(Component, Default, Debug, Deref)]
pub struct OldVisibleEntityLayers(BTreeSet<Entity>);

impl OldVisibleEntityLayers {
    pub fn get(&self) -> &BTreeSet<Entity> {
        &self.0
    }
}

/// Maps the protocol-level main-arm setting to the entity metadata enum.
pub(crate) fn map_main_arm(arm: MainArm) -> HumanoidArm {
    match arm {
        MainArm::Left => HumanoidArm::Left,
        MainArm::Right => HumanoidArm::Right,
    }
}

/// A system for adding [`Despawned`] components to disconnected clients. This
/// works by listening for removed [`Client`] components.
pub fn despawn_disconnected_clients(
    mut commands: Commands,
    mut disconnected_clients: RemovedComponents<Client>,
) {
    for entity in disconnected_clients.read() {
        if let Ok(mut entity) = commands.get_entity(entity) {
            entity.insert(Despawned);
        }
    }
}

fn update_chunk_load_dist(
    mut clients: Query<(&mut Client, &ViewDistance, &OldViewDistance), Changed<ViewDistance>>,
) {
    for (mut client, dist, old_dist) in &mut clients {
        if client.is_added() {
            // Join game packet includes the view distance.
            continue;
        }

        if dist.0 != old_dist.0 {
            // Note: This packet is just aesthetic.
            client.write_packet(&SetChunkCacheRadiusS2c {
                view_distance: VarInt(dist.0.into()),
            });
        }
    }
}

fn handle_layer_messages(
    mut clients: Query<(
        Entity,
        &EntityId,
        &mut Client,
        &mut EntityRemoveBuf,
        OldView,
        &OldVisibleChunkLayer,
        &mut VisibleEntityLayers,
        &OldVisibleEntityLayers,
    )>,
    chunk_layers: Query<&ChunkLayer>,
    entity_layers: Query<&EntityLayer>,
    entities: Query<(EntityInitQuery, &OldPosition)>,
) {
    clients.par_iter_mut().for_each(
        |(
            self_entity,
            self_entity_id,
            mut client,
            mut remove_buf,
            old_view,
            old_visible_chunk_layer,
            mut visible_entity_layers,
            old_visible_entity_layers,
        )| {
            let block_pos = BlockPos::from(old_view.old_pos.get());
            let old_view = old_view.get();

            fn in_radius(p0: BlockPos, p1: BlockPos, radius_squared: u32) -> bool {
                let dist_squared =
                    (p1.x - p0.x).pow(2) + (p1.y - p0.y).pow(2) + (p1.z - p0.z).pow(2);

                dist_squared as u32 <= radius_squared
            }

            // Chunk layer messages
            if let Ok(chunk_layer) = chunk_layers.get(old_visible_chunk_layer.get()) {
                let messages = chunk_layer.messages();
                let bytes = messages.bytes();

                // Global messages
                for (msg, range) in messages.iter_global() {
                    match msg {
                        crate::layer::chunk::GlobalMsg::Packet => {
                            client.write_packet_bytes(&bytes[range]);
                        }
                        crate::layer::chunk::GlobalMsg::PacketExcept { except } => {
                            if self_entity != except {
                                client.write_packet_bytes(&bytes[range]);
                            }
                        }
                    }
                }

                let mut chunk_biome_buf = vec![];

                // Local messages
                messages.query_local(old_view, |msg, range| match msg {
                    crate::layer::chunk::LocalMsg::PacketAt { .. } => {
                        client.write_packet_bytes(&bytes[range]);
                    }
                    crate::layer::chunk::LocalMsg::PacketAtExcept { except, .. } => {
                        if self_entity != except {
                            client.write_packet_bytes(&bytes[range]);
                        }
                    }
                    crate::layer::chunk::LocalMsg::RadiusAt {
                        center,
                        radius_squared,
                    } => {
                        if in_radius(block_pos, center, radius_squared) {
                            client.write_packet_bytes(&bytes[range]);
                        }
                    }
                    crate::layer::chunk::LocalMsg::RadiusAtExcept {
                        center,
                        radius_squared,
                        except,
                    } => {
                        if self_entity != except && in_radius(block_pos, center, radius_squared) {
                            client.write_packet_bytes(&bytes[range]);
                        }
                    }
                    crate::layer::chunk::LocalMsg::ChangeBiome { pos } => {
                        chunk_biome_buf.push(ChunkBiome {
                            pos,
                            data: (&bytes[range]).into(),
                        });
                    }
                    crate::layer::chunk::LocalMsg::ChangeChunkState { pos } => {
                        match &bytes[range] {
                            [ChunkLayer::LOAD, .., ChunkLayer::UNLOAD] => {
                                // Chunk is being loaded and unloaded on the
                                // same tick, so there's no need to do anything.
                                debug_assert!(chunk_layer.chunk(pos).is_none());
                            }
                            [.., ChunkLayer::LOAD | ChunkLayer::OVERWRITE] => {
                                // Load chunk.
                                let chunk = chunk_layer.chunk(pos).expect("chunk must exist");
                                chunk.write_init_packets(&mut *client, pos, chunk_layer.info());
                                client.viewed_chunks.insert(
                                    (old_visible_chunk_layer.get(), pos),
                                    chunk.viewer_token(),
                                );
                            }
                            [.., ChunkLayer::UNLOAD] => {
                                // Unload chunk.
                                client.write_packet(&ForgetLevelChunkS2c { pos });
                                client
                                    .viewed_chunks
                                    .remove(&(old_visible_chunk_layer.get(), pos));
                                debug_assert!(chunk_layer.chunk(pos).is_none());
                            }
                            _ => unreachable!("invalid message data while changing chunk state"),
                        }
                    }
                });

                if !chunk_biome_buf.is_empty() {
                    client.write_packet(&ChunksBiomesS2c {
                        chunks: chunk_biome_buf.into(),
                    });
                }
            }

            // Entity layer messages
            for &layer_id in &old_visible_entity_layers.0 {
                if let Ok(layer) = entity_layers.get(layer_id) {
                    let messages = layer.messages();
                    let bytes = messages.bytes();

                    // Global messages
                    for (msg, range) in messages.iter_global() {
                        match msg {
                            crate::layer::entity::GlobalMsg::Packet => {
                                client.write_packet_bytes(&bytes[range]);
                            }
                            crate::layer::entity::GlobalMsg::PacketExcept { except } => {
                                if self_entity != except {
                                    client.write_packet_bytes(&bytes[range]);
                                }
                            }
                            crate::layer::entity::GlobalMsg::DespawnLayer => {
                                // Remove this entity layer. The changes to the visible entity layer
                                // set will be detected by the `update_view_and_layers` system and
                                // despawning of entities will happen there.
                                visible_entity_layers.0.remove(&layer_id);
                            }
                        }
                    }

                    // Local messages
                    messages.query_local(old_view, |msg, range| match msg {
                        crate::layer::entity::LocalMsg::DespawnEntity { dest_layer, .. } => {
                            if !old_visible_entity_layers.0.contains(&dest_layer) {
                                let mut bytes = &bytes[range];

                                while let Ok(id) = bytes.read_i32::<NativeEndian>() {
                                    if self_entity_id.get() != id {
                                        remove_buf.push(id);
                                    }
                                }
                            }
                        }
                        crate::layer::entity::LocalMsg::DespawnEntityTransition {
                            dest_pos,
                            ..
                        } => {
                            if !old_view.contains(dest_pos) {
                                let mut bytes = &bytes[range];

                                while let Ok(id) = bytes.read_i32::<NativeEndian>() {
                                    if self_entity_id.get() != id {
                                        remove_buf.push(id);
                                    }
                                }
                            }
                        }
                        crate::layer::entity::LocalMsg::SpawnEntity { src_layer, .. } => {
                            if !old_visible_entity_layers.0.contains(&src_layer) {
                                let mut bytes = &bytes[range];

                                while let Ok(u64) = bytes.read_u64::<NativeEndian>() {
                                    let entity = Entity::from_bits(u64);

                                    if self_entity != entity
                                        && let Ok((init, old_pos)) = entities.get(entity)
                                    {
                                        remove_buf.send_and_clear(&mut *client);

                                        // Spawn at the entity's old position since we may get a
                                        // relative movement packet for this entity in a later
                                        // iteration of the loop.
                                        init.write_init_packets(old_pos.get(), &mut *client);
                                    }
                                }
                            }
                        }
                        crate::layer::entity::LocalMsg::SpawnEntityTransition {
                            src_pos, ..
                        } => {
                            if !old_view.contains(src_pos) {
                                let mut bytes = &bytes[range];

                                while let Ok(u64) = bytes.read_u64::<NativeEndian>() {
                                    let entity = Entity::from_bits(u64);

                                    if self_entity != entity
                                        && let Ok((init, old_pos)) = entities.get(entity)
                                    {
                                        remove_buf.send_and_clear(&mut *client);

                                        // Spawn at the entity's old position since we may get a
                                        // relative movement packet for this entity in a later
                                        // iteration of the loop.
                                        init.write_init_packets(old_pos.get(), &mut *client);
                                    }
                                }
                            }
                        }
                        crate::layer::entity::LocalMsg::PacketAt { .. } => {
                            client.write_packet_bytes(&bytes[range]);
                        }
                        crate::layer::entity::LocalMsg::PacketAtExcept { except, .. } => {
                            if self_entity != except {
                                client.write_packet_bytes(&bytes[range]);
                            }
                        }
                        crate::layer::entity::LocalMsg::RadiusAt {
                            center,
                            radius_squared,
                        } => {
                            if in_radius(block_pos, center, radius_squared) {
                                client.write_packet_bytes(&bytes[range]);
                            }
                        }
                        crate::layer::entity::LocalMsg::RadiusAtExcept {
                            center,
                            radius_squared,
                            except,
                        } => {
                            if self_entity != except && in_radius(block_pos, center, radius_squared)
                            {
                                client.write_packet_bytes(&bytes[range]);
                            }
                        }
                    });

                    remove_buf.send_and_clear(&mut *client);
                }
            }
        },
    );
}

/// This message will be emitted when a entity is unloaded for a client (e.g when
/// moving out of range of the entity).
#[derive(Debug, Clone, PartialEq, Message)]
pub struct UnloadEntityForClientMessage {
    /// The client to unload the entity for.
    pub client: Entity,
    /// The entity ID of the entity that will be unloaded.
    pub entity_unloaded: Entity,
}

/// This message will be emitted when a entity is loaded for a client (e.g when
/// moving into range of the entity).
#[derive(Debug, Clone, PartialEq, Message)]
pub struct LoadEntityForClientMessage {
    /// The client to load the entity for.
    pub client: Entity,
    /// The entity that will be loaded.
    pub entity_loaded: Entity,
}

pub(crate) fn update_view_and_layers(
    mut clients: Query<
        (
            Entity,
            &mut Client,
            &mut EntityRemoveBuf,
            &VisibleChunkLayer,
            &mut OldVisibleChunkLayer,
            Ref<VisibleEntityLayers>,
            &mut OldVisibleEntityLayers,
            &Position,
            &OldPosition,
            &ViewDistance,
            &OldViewDistance,
        ),
        Or<(
            Changed<VisibleChunkLayer>,
            Changed<VisibleEntityLayers>,
            Changed<Position>,
            Changed<ViewDistance>,
        )>,
    >,
    chunk_layers: Query<&ChunkLayer>,
    entity_layers: Query<&EntityLayer>,
    entity_ids: Query<&EntityId>,
    entity_init: Query<(EntityInitQuery, &Position)>,

    mut unload_entity_writer: MessageWriter<UnloadEntityForClientMessage>,
    mut load_entity_writer: MessageWriter<LoadEntityForClientMessage>,
) {
    // Wrap the messages in this, so we only need one channel.
    enum ChannelMessage {
        UnloadEntity(UnloadEntityForClientMessage),
        LoadEntity(LoadEntityForClientMessage),
    }

    let (tx, rx) = std::sync::mpsc::channel();

    (clients).par_iter_mut().for_each(
        |(
            self_entity,
            mut client,
            mut remove_buf,
            chunk_layer,
            mut old_chunk_layer,
            visible_entity_layers,
            mut old_visible_entity_layers,
            pos,
            old_pos,
            view_dist,
            old_view_dist,
        )| {
            let view = ChunkView::new(ChunkPos::from(pos.0), view_dist.0);
            let old_view = ChunkView::new(ChunkPos::from(old_pos.get()), old_view_dist.0);

            // Make sure the center chunk is set before loading chunks! Otherwise the client
            // may ignore the chunk.
            if old_view.pos != view.pos {
                client.write_packet(&SetChunkCacheCenterS2c {
                    chunk_x: VarInt(view.pos.x),
                    chunk_z: VarInt(view.pos.z),
                });
            }

            // Was the client's chunk layer changed?
            if old_chunk_layer.0 != chunk_layer.0 {
                let new_chunk_layer = chunk_layers.get(chunk_layer.0).ok();

                if let Ok(layer) = chunk_layers.get(old_chunk_layer.0) {
                    for pos in old_view.iter() {
                        if layer.chunk(pos).is_some() {
                            let stays_loaded = view.contains(pos)
                                && new_chunk_layer.is_some_and(|layer| layer.chunk(pos).is_some());
                            if !stays_loaded {
                                client.write_packet(&ForgetLevelChunkS2c { pos });
                            }
                        }
                    }
                }

                client
                    .viewed_chunks
                    .retain(|(layer, _), _| *layer != old_chunk_layer.0);

                // Load all chunks in the new view.
                if let Some(layer) = new_chunk_layer {
                    for pos in view.iter() {
                        if let Some(chunk) = layer.chunk(pos) {
                            chunk.write_init_packets(&mut *client, pos, layer.info());
                            client
                                .viewed_chunks
                                .insert((chunk_layer.0, pos), chunk.viewer_token());
                        }
                    }
                }

                // Unload all entities from the old view in all old visible entity layers.
                // TODO: can we skip this step if old dimension != new dimension?
                for &layer in &old_visible_entity_layers.0 {
                    if let Ok(layer) = entity_layers.get(layer) {
                        for pos in old_view.iter() {
                            for entity in layer.entities_at(pos) {
                                if self_entity != entity
                                    && let Ok(id) = entity_ids.get(entity)
                                {
                                    tx.send(ChannelMessage::UnloadEntity(
                                        UnloadEntityForClientMessage {
                                            client: self_entity,
                                            entity_unloaded: entity,
                                        },
                                    ))
                                    .unwrap();

                                    remove_buf.push(id.get());
                                }
                            }
                        }
                    }
                }

                remove_buf.send_and_clear(&mut *client);

                // Load all entities in the new view from all new visible entity layers.
                for &layer in &visible_entity_layers.0 {
                    if let Ok(layer) = entity_layers.get(layer) {
                        for pos in view.iter() {
                            for entity in layer.entities_at(pos) {
                                if self_entity != entity
                                    && let Ok((init, pos)) = entity_init.get(entity)
                                {
                                    tx.send(ChannelMessage::LoadEntity(
                                        LoadEntityForClientMessage {
                                            client: self_entity,
                                            entity_loaded: entity,
                                        },
                                    ))
                                    .unwrap();

                                    init.write_init_packets(pos.get(), &mut *client);
                                }
                            }
                        }
                    }
                }
            } else {
                // Update the client's visible entity layers.
                if visible_entity_layers.is_changed() {
                    // Unload all entity layers that are no longer visible in the old view.
                    for &layer in old_visible_entity_layers
                        .0
                        .difference(&visible_entity_layers.0)
                    {
                        if let Ok(layer) = entity_layers.get(layer) {
                            for pos in old_view.iter() {
                                for entity in layer.entities_at(pos) {
                                    if self_entity != entity
                                        && let Ok(id) = entity_ids.get(entity)
                                    {
                                        tx.send(ChannelMessage::UnloadEntity(
                                            UnloadEntityForClientMessage {
                                                client: self_entity,
                                                entity_unloaded: entity,
                                            },
                                        ))
                                        .unwrap();

                                        remove_buf.push(id.get());
                                    }
                                }
                            }
                        }
                    }

                    remove_buf.send_and_clear(&mut *client);

                    // Load all entity layers that are newly visible in the old view.
                    for &layer in visible_entity_layers
                        .0
                        .difference(&old_visible_entity_layers.0)
                    {
                        if let Ok(layer) = entity_layers.get(layer) {
                            for pos in old_view.iter() {
                                for entity in layer.entities_at(pos) {
                                    if self_entity != entity
                                        && let Ok((init, pos)) = entity_init.get(entity)
                                    {
                                        tx.send(ChannelMessage::LoadEntity(
                                            LoadEntityForClientMessage {
                                                client: self_entity,
                                                entity_loaded: entity,
                                            },
                                        ))
                                        .unwrap();

                                        init.write_init_packets(pos.get(), &mut *client);
                                    }
                                }
                            }
                        }
                    }
                }

                // Update the client's view (chunk position and view distance)
                if old_view != view {
                    // Unload chunks and entities in the old view and load chunks and entities in
                    // the new view. We don't need to do any work where the old and new view
                    // overlap.

                    // Unload chunks in the old view.
                    if let Ok(layer) = chunk_layers.get(chunk_layer.0) {
                        for pos in old_view.diff(view) {
                            if layer.chunk(pos).is_some() {
                                client.write_packet(&ForgetLevelChunkS2c { pos });
                            }
                            client.viewed_chunks.remove(&(chunk_layer.0, pos));
                        }
                    }

                    // Load chunks in the new view.
                    if let Ok(layer) = chunk_layers.get(chunk_layer.0) {
                        for pos in view.diff(old_view) {
                            if let Some(chunk) = layer.chunk(pos) {
                                chunk.write_init_packets(&mut *client, pos, layer.info());
                                client
                                    .viewed_chunks
                                    .insert((chunk_layer.0, pos), chunk.viewer_token());
                            }
                        }
                    }

                    // Unload entities from the new visible layers (since we updated it above).
                    for &layer in &visible_entity_layers.0 {
                        if let Ok(layer) = entity_layers.get(layer) {
                            for pos in old_view.diff(view) {
                                for entity in layer.entities_at(pos) {
                                    if self_entity != entity
                                        && let Ok(id) = entity_ids.get(entity)
                                    {
                                        tx.send(ChannelMessage::UnloadEntity(
                                            UnloadEntityForClientMessage {
                                                client: self_entity,
                                                entity_unloaded: entity,
                                            },
                                        ))
                                        .unwrap();

                                        remove_buf.push(id.get());
                                    }
                                }
                            }
                        }
                    }

                    // Load entities from the new visible layers.
                    for &layer in &visible_entity_layers.0 {
                        if let Ok(layer) = entity_layers.get(layer) {
                            for pos in view.diff(old_view) {
                                for entity in layer.entities_at(pos) {
                                    if self_entity != entity
                                        && let Ok((init, pos)) = entity_init.get(entity)
                                    {
                                        tx.send(ChannelMessage::LoadEntity(
                                            LoadEntityForClientMessage {
                                                client: self_entity,
                                                entity_loaded: entity,
                                            },
                                        ))
                                        .unwrap();

                                        init.write_init_packets(pos.get(), &mut *client);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Update the old layers.

            old_chunk_layer.0 = chunk_layer.0;

            if visible_entity_layers.is_changed() {
                old_visible_entity_layers
                    .0
                    .clone_from(&visible_entity_layers.0);
            }
        },
    );

    // Send the messages.
    for message in rx.try_iter() {
        match message {
            ChannelMessage::UnloadEntity(message) => {
                unload_entity_writer.write(message);
            }
            ChannelMessage::LoadEntity(message) => {
                load_entity_writer.write(message);
            }
        };
    }
}

pub(crate) fn update_game_mode(mut clients: Query<(&mut Client, &GameMode), Changed<GameMode>>) {
    for (mut client, game_mode) in &mut clients {
        if client.is_added() {
            // Game join packet includes the initial game mode.
            continue;
        }

        client.write_packet(&GameEventS2c {
            kind: GameEventKind::ChangeGameMode,
            value: *game_mode as i32 as f32,
        })
    }
}

fn update_food_saturation_health(
    mut clients: Query<
        (&mut Client, &Food, &Saturation, &Health),
        Or<(Changed<Food>, Changed<Saturation>, Changed<Health>)>,
    >,
) {
    for (mut client, food, saturation, health) in &mut clients {
        client.write_packet(&SetHealthS2c {
            health: health.0,
            food: VarInt(food.0),
            food_saturation: saturation.0,
        });
    }
}

fn update_old_view_dist(
    mut clients: Query<(&mut OldViewDistance, &ViewDistance), Changed<ViewDistance>>,
) {
    for (mut old_dist, dist) in &mut clients {
        old_dist.0 = dist.0;
    }
}

fn update_tags(tags: Res<TagsRegistry>, mut clients: Query<&mut Client>) {
    if tags.is_changed() {
        for mut client in &mut clients {
            // New clients already receive the latest tags in initial_join.
            if !client.is_added() {
                client.write_packet_bytes(tags.sync_tags_packet());
            }
        }
    }
}

fn flush_packets(
    mut clients: Query<(Entity, Option<&Username>, &mut Client)>,
    mut commands: Commands,
) {
    for (entity, username, mut client) in &mut clients {
        if let Err(e) = client.bypass_change_detection().flush_packets() {
            let name = username.map_or("<unknown>", |name| name.0.as_str());
            warn!("Disconnecting {name} ({entity:?}) after an outgoing packet error: {e:#}");
            commands.entity(entity).remove::<Client>();
        }
    }
}

fn init_tracked_data(
    mut clients: Query<(&mut Client, &EntityId, &TrackedData), Added<TrackedData>>,
) {
    for (mut client, id, tracked_data) in &mut clients {
        if let Some(init_data) = tracked_data.init_data() {
            client.write_packet(&SetEntityDataS2c {
                entity_id: VarInt(id.get()),
                tracked_values: init_data.into(),
            });
        }
    }
}

fn update_tracked_data(mut clients: Query<(&mut Client, &EntityId, &TrackedData)>) {
    for (mut client, id, tracked_data) in &mut clients {
        if let Some(update_data) = tracked_data.update_data() {
            client.write_packet(&SetEntityDataS2c {
                entity_id: VarInt(id.get()),
                tracked_values: update_data.into(),
            });
        }
    }
}

fn init_tracked_attributes(
    mut clients: Query<(&mut Client, &EntityId, &EntityAttributes), Added<EntityAttributes>>,
) {
    for (mut client, id, attributes) in &mut clients {
        client.write_packet(&UpdateAttributesS2c {
            entity_id: VarInt(id.get()),
            properties: attributes.to_properties().into(),
        });
    }
}

fn update_tracked_attributes(
    mut clients: Query<(&mut Client, &EntityId, &TrackedEntityAttributes)>,
) {
    for (mut client, id, attributes) in &mut clients {
        let properties = attributes.get_properties();
        if !properties.is_empty() {
            client.write_packet(&UpdateAttributesS2c {
                entity_id: VarInt(id.get()),
                properties: properties.into(),
            });
        }
    }
}
