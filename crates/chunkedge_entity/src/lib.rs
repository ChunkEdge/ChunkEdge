#![doc = include_str!("../README.md")]
#![allow(
    clippy::unseparated_literal_suffix,
    clippy::manual_string_new,
    clippy::needless_raw_strings
)]

pub mod active_status_effects;
pub mod attributes;
mod flags;
pub mod hitbox;
pub mod manager;
pub mod query;
pub mod tracked_data;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use chunkedge_binary::{Decode, Encode, IdOr, TextComponent, VarInt};
use chunkedge_math::{DVec3, Vec3};
use chunkedge_registry::RegistryCodec;
use chunkedge_server_common::{Despawned, UniqueId};
use derive_more::{Deref, DerefMut};
pub use manager::EntityManager;
use paste::paste;
use tracing::warn;
use tracked_data::TrackedData;

use crate::attributes::TrackedEntityAttributes;

include!(concat!(env!("OUT_DIR"), "/entity.rs"));
include!(concat!(env!("OUT_DIR"), "/entity_enums.rs"));
include!(concat!(env!("OUT_DIR"), "/painting_variant.rs"));

pub struct EntityPlugin;

/// When new Minecraft entities are initialized and added to
/// [`EntityManager`].
///
/// Systems that need Minecraft entities to be in a valid state should run
/// _after_ this set.
///
/// This set lives in [`PostUpdate`].
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct InitEntitiesSet;

/// When tracked data is written to the entity's [`TrackedData`] component.
/// Systems that modify tracked data should run _before_ this.
///
/// This set lives in [`PostUpdate`].
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct UpdateTrackedDataSet;

/// When derived entity state is copied into tracked components ahead of
/// tracked-data serialization.
///
/// This set lives in [`PostUpdate`].
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct UpdateDerivedEntityDataSet;

/// When entities are updated and changes from the current tick are cleared.
/// Systems that need to observe changes to entities (Such as the difference
/// between [`Position`] and [`OldPosition`]) should run _before_ this set (and
/// probably after [`InitEntitiesSet`]).
///
/// This set lives in [`PostUpdate`].
#[derive(SystemSet, Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct ClearEntityChangesSet;

impl Plugin for EntityPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(EntityManager::new())
            .configure_sets(
                PostUpdate,
                (
                    InitEntitiesSet,
                    UpdateDerivedEntityDataSet.after(InitEntitiesSet),
                    UpdateTrackedDataSet.after(UpdateDerivedEntityDataSet),
                    ClearEntityChangesSet
                        .after(InitEntitiesSet)
                        .after(UpdateDerivedEntityDataSet)
                        .after(UpdateTrackedDataSet),
                ),
            )
            .add_systems(
                PostUpdate,
                (remove_despawned_from_manager, init_entities)
                    .chain()
                    .in_set(InitEntitiesSet),
            )
            .add_systems(
                PostUpdate,
                (
                    clear_status_changes,
                    clear_animation_changes,
                    clear_tracked_data_changes,
                    clear_tracked_attributes_changes,
                    update_old_position,
                    update_old_layer_id,
                )
                    .in_set(ClearEntityChangesSet),
            );

        add_tracked_data_systems(app);
    }
}

fn update_old_position(mut query: Query<(&Position, &mut OldPosition)>) {
    for (pos, mut old_pos) in &mut query {
        old_pos.0 = pos.0;
    }
}

fn update_old_layer_id(mut query: Query<(&EntityLayerId, &mut OldEntityLayerId)>) {
    for (loc, mut old_loc) in &mut query {
        old_loc.0 = loc.0;
    }
}

fn remove_despawned_from_manager(
    entities: Query<&EntityId, (With<EntityKind>, With<Despawned>)>,
    mut manager: ResMut<EntityManager>,
) {
    for id in &entities {
        manager.id_to_entity.remove(&id.0);
    }
}

fn init_entities(
    mut entities: Query<
        (Entity, &mut EntityId, &Position, &mut OldPosition),
        (Added<EntityKind>, Without<Despawned>),
    >,
    mut manager: ResMut<EntityManager>,
) {
    for (entity, mut id, pos, mut old_pos) in &mut entities {
        *old_pos = OldPosition::new(pos.0);

        if *id == EntityId::default() {
            *id = manager.next_id();
        }

        if let Some(conflict) = manager.id_to_entity.insert(id.0, entity) {
            warn!(
                "entity {entity:?} has conflicting entity ID of {} with entity {conflict:?}",
                id.0
            );
        }
    }
}

fn clear_status_changes(mut statuses: Query<&mut EntityStatuses, Changed<EntityStatuses>>) {
    for mut statuses in &mut statuses {
        statuses.0 = 0;
    }
}

fn clear_animation_changes(
    mut animations: Query<&mut EntityAnimations, Changed<EntityAnimations>>,
) {
    for mut animations in &mut animations {
        animations.animations = 0;
        animations.swings.clear();
    }
}

fn clear_tracked_data_changes(mut tracked_data: Query<&mut TrackedData, Changed<TrackedData>>) {
    for mut tracked_data in &mut tracked_data {
        tracked_data.clear_update_values();
    }
}

fn clear_tracked_attributes_changes(
    mut attributes: Query<&mut TrackedEntityAttributes, Changed<TrackedEntityAttributes>>,
) {
    for mut attributes in &mut attributes {
        attributes.clear();
    }
}

/// Contains the entity layer an entity is on.
#[derive(Component, Copy, Clone, PartialEq, Eq, Debug, Deref)]
pub struct EntityLayerId(pub Entity);

impl Default for EntityLayerId {
    fn default() -> Self {
        Self(Entity::PLACEHOLDER)
    }
}

impl PartialEq<OldEntityLayerId> for EntityLayerId {
    fn eq(&self, other: &OldEntityLayerId) -> bool {
        self.0 == other.0
    }
}

/// The value of [`EntityLayerId`] from the end of the previous tick.
#[derive(Component, Copy, Clone, PartialEq, Eq, Debug, Deref)]
pub struct OldEntityLayerId(Entity);

impl OldEntityLayerId {
    pub fn get(&self) -> Entity {
        self.0
    }
}

impl Default for OldEntityLayerId {
    fn default() -> Self {
        Self(Entity::PLACEHOLDER)
    }
}

impl PartialEq<EntityLayerId> for OldEntityLayerId {
    fn eq(&self, other: &EntityLayerId) -> bool {
        self.0 == other.0
    }
}

#[derive(Component, Copy, Clone, PartialEq, Default, Debug, Deref, DerefMut)]
pub struct Position(pub DVec3);

impl Position {
    pub fn new<P: Into<DVec3>>(pos: P) -> Self {
        Self(pos.into())
    }

    pub fn get(self) -> DVec3 {
        self.0
    }

    pub fn set<P: Into<DVec3>>(&mut self, pos: P) {
        self.0 = pos.into();
    }
}

impl PartialEq<OldPosition> for Position {
    fn eq(&self, other: &OldPosition) -> bool {
        self.0 == other.0
    }
}

/// The value of [`Position`] from the end of the previous tick.
///
/// **NOTE**: You should not modify this component after the entity is spawned.
#[derive(Component, Clone, PartialEq, Default, Debug, Deref)]
pub struct OldPosition(DVec3);

impl OldPosition {
    pub fn new<P: Into<DVec3>>(pos: P) -> Self {
        Self(pos.into())
    }

    pub fn get(&self) -> DVec3 {
        self.0
    }
}

impl PartialEq<Position> for OldPosition {
    fn eq(&self, other: &Position) -> bool {
        self.0 == other.0
    }
}

/// Describes the direction an entity is looking using pitch and yaw angles.
#[derive(Component, Copy, Clone, PartialEq, Default, Debug)]
pub struct Look {
    /// The yaw angle in degrees, where:
    /// - `-90` is looking east (towards positive x).
    /// - `0` is looking south (towards positive z).
    /// - `90` is looking west (towards negative x).
    /// - `180` is looking north (towards negative z).
    ///
    /// Values -180 to 180 are also valid.
    pub yaw: f32,
    /// The pitch angle in degrees, where:
    /// - `-90` is looking straight up.
    /// - `0` is looking straight ahead.
    /// - `90` is looking straight down.
    pub pitch: f32,
}

impl Look {
    pub const fn new(yaw: f32, pitch: f32) -> Self {
        Self { yaw, pitch }
    }

    /// Gets a normalized direction vector from the yaw and pitch.
    pub fn vec(self) -> Vec3 {
        let (yaw_sin, yaw_cos) = (self.yaw + 90.0).to_radians().sin_cos();
        let (pitch_sin, pitch_cos) = (-self.pitch).to_radians().sin_cos();

        Vec3::new(yaw_cos * pitch_cos, pitch_sin, yaw_sin * pitch_cos)
    }

    /// Sets the yaw and pitch using a normalized direction vector.
    pub fn set_vec(&mut self, dir: Vec3) {
        debug_assert!(
            dir.is_normalized(),
            "the direction vector should be normalized"
        );

        // Preserve the current yaw if we're looking straight up or down.
        if dir.x != 0.0 || dir.z != 0.0 {
            self.yaw = f32::atan2(dir.z, dir.x).to_degrees() - 90.0;
        }

        self.pitch = -(dir.y).asin().to_degrees();
    }
}

#[derive(Component, Copy, Clone, PartialEq, Eq, Default, Debug, Deref, DerefMut)]
pub struct OnGround(pub bool);

/// A Minecraft entity's ID according to the protocol.
///
/// IDs should be _unique_ for the duration of the server and  _constant_ for
/// the lifetime of the entity. IDs of -1 (the default) will be assigned to
/// something else on the tick the entity is added. If you need to know the ID
/// ahead of time, set this component to the value returned by
/// [`EntityManager::next_id`] before spawning.
#[derive(Component, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Deref)]
pub struct EntityId(i32);

impl EntityId {
    /// Returns the underlying entity ID as an integer.
    pub fn get(self) -> i32 {
        self.0
    }
}

/// Returns an entity ID of -1.
impl Default for EntityId {
    fn default() -> Self {
        Self(-1)
    }
}

#[derive(Component, Copy, Clone, PartialEq, Default, Debug, Deref, DerefMut)]
pub struct HeadYaw(pub f32);

/// Entity velocity in blocks per tick
#[derive(Component, Copy, Clone, Default, Debug, Deref, DerefMut)]
pub struct Velocity(pub DVec3);

// TODO: don't make statuses and animations components.

#[derive(Component, Copy, Clone, Default, Debug, Deref, DerefMut)]
pub struct EntityStatuses(pub u64);

impl EntityStatuses {
    pub fn trigger(&mut self, status: EntityStatus) {
        self.set(status, true);
    }

    pub fn set(&mut self, status: EntityStatus, triggered: bool) {
        self.0 |= u64::from(triggered) << status as u64;
    }

    pub fn get(&self, status: EntityStatus) -> bool {
        (self.0 >> status as u64) & 1 == 1
    }
}

#[derive(Component, Default, Debug, Clone)]
pub struct EntityAnimations {
    pub(crate) animations: u8,
    pub(crate) swings: Vec<(chunkedge_protocol::Hand, chunkedge_item::SwingAnimation)>,
}

impl EntityAnimations {
    /// Queues the hand and item animation sent by the swing packet.
    pub fn trigger_swing(
        &mut self,
        hand: chunkedge_protocol::Hand,
        animation: chunkedge_item::SwingAnimation,
    ) {
        self.swings.push((hand, animation));
    }

    pub fn trigger(&mut self, anim: EntityAnimation) {
        self.set(anim, true);
    }

    pub fn set(&mut self, anim: EntityAnimation, triggered: bool) {
        self.animations |= u8::from(triggered) << anim as u8;
    }

    pub fn get(&self, anim: EntityAnimation) -> bool {
        (self.animations >> anim as u8) & 1 == 1
    }
}

/// Extra integer data passed to the entity spawn packet. The meaning depends on
/// the type of entity being spawned.
///
/// Some examples:
/// - **Experience Orb**: Experience count
/// - **(Glowing) Item Frame**: Rotation
/// - **Painting**: Rotation
/// - **Falling Block**: Block state
/// - **Fishing Bobber**: Hook entity ID
/// - **Warden**: Initial pose
#[derive(Component, Default, Debug, Deref, DerefMut)]
pub struct ObjectData(pub i32);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct VillagerData {
    pub kind: VillagerType,
    pub profession: VillagerProfession,
    pub level: i32,
}

impl VillagerData {
    pub const fn new(kind: VillagerType, profession: VillagerProfession, level: i32) -> Self {
        Self {
            kind,
            profession,
            level,
        }
    }
}

impl Default for VillagerData {
    fn default() -> Self {
        Self {
            kind: Default::default(),
            profession: Default::default(),
            level: 1,
        }
    }
}

impl Encode for VillagerData {
    fn encode(&self, mut w: impl std::io::Write) -> anyhow::Result<()> {
        self.kind.encode(&mut w)?;
        self.profession.encode(&mut w)?;
        VarInt(self.level).encode(w)
    }
}

impl Decode<'_> for VillagerData {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        Ok(Self {
            kind: VillagerType::decode(r)?,
            profession: VillagerProfession::decode(r)?,
            level: VarInt::decode(r)?.0,
        })
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct PaintingVariantDefinition {
    pub width: i32,
    pub height: i32,
    pub asset_id: String,
    pub title: Option<chunkedge_protocol::Text>,
    pub author: Option<chunkedge_protocol::Text>,
}

impl Encode for PaintingVariantDefinition {
    fn encode(&self, mut w: impl std::io::Write) -> anyhow::Result<()> {
        VarInt(self.width).encode(&mut w)?;
        VarInt(self.height).encode(&mut w)?;
        self.asset_id.encode(&mut w)?;
        self.title.clone().map(TextComponent::from).encode(&mut w)?;
        self.author.clone().map(TextComponent::from).encode(w)
    }
}

#[derive(Clone, Copy, PartialEq, PartialOrd, Debug, Encode, Decode)]
pub struct EulerAngle {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

#[derive(Copy, Clone, Debug)]
struct OptionalInt(Option<i32>);

impl Encode for OptionalInt {
    fn encode(&self, w: impl std::io::Write) -> anyhow::Result<()> {
        if let Some(n) = self.0 {
            VarInt(n.wrapping_add(1))
        } else {
            VarInt(0)
        }
        .encode(w)
    }
}

impl Decode<'_> for OptionalInt {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        let n = VarInt::decode(r)?.0;

        Ok(Self(if n == 0 {
            None
        } else {
            Some(n.wrapping_sub(1))
        }))
    }
}

#[derive(Clone, Copy, Debug)]
struct OptionalBlockState(Option<chunkedge_protocol::BlockState>);

impl Encode for OptionalBlockState {
    fn encode(&self, w: impl std::io::Write) -> anyhow::Result<()> {
        match self.0 {
            None => VarInt(0).encode(w),
            Some(state) => {
                let id = i32::from(state.to_raw());

                if id == 0 {
                    anyhow::bail!("air cannot be encoded as optional block state");
                }

                VarInt(id).encode(w)
            }
        }
    }
}

impl Decode<'_> for OptionalBlockState {
    fn decode(r: &mut &[u8]) -> anyhow::Result<Self> {
        let id = VarInt::decode(r)?.0;

        if id == 0 {
            return Ok(Self(None));
        }

        let id =
            u16::try_from(id).map_err(|_| anyhow::anyhow!("invalid optional block state ID"))?;
        let state = chunkedge_protocol::BlockState::from_raw(id)
            .ok_or_else(|| anyhow::anyhow!("invalid optional block state ID"))?;

        Ok(Self(Some(state)))
    }
}

// Either plugin can be used on its own.
struct VariantPlugin;

impl Plugin for VariantPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            PreStartup,
            (|world: &mut World| {
                let tables = VariantTables::new(world.get_resource::<RegistryCodec>());
                world.insert_resource(tables);
            })
            .after(chunkedge_registry::RegistrySet),
        );
    }
}

fn install_variant_tables(app: &mut App) {
    if !app.is_plugin_added::<VariantPlugin>() {
        app.add_plugins(VariantPlugin);
    }
}

fn resolve_ids<const N: usize>(
    codec: Option<&RegistryCodec>,
    registry: &str,
    names: [&str; N],
) -> [VarInt; N] {
    // Standalone entity apps use vanilla order. For removed variants use the
    // first remaining entry, like vanilla's getDefaultOrAny.
    std::array::from_fn(|i| {
        VarInt(codec.map_or(i as i32, |codec| {
            codec.entry_id(registry, names[i]).unwrap_or(0)
        }))
    })
}

/// A vanilla painting follows its name if registries are reordered. An explicit
/// ID always refers to the final registry sent to clients.
#[derive(Clone, Debug, PartialEq)]
pub enum PaintingVariantRef {
    Vanilla(PaintingVariant),
    Id(chunkedge_protocol::RegistryId),
    Inline(PaintingVariantDefinition),
}

impl PaintingVariantRef {
    fn network_value(&self, tables: &VariantTables) -> IdOr<&PaintingVariantDefinition> {
        match self {
            Self::Vanilla(variant) => IdOr::id(tables.painting_ids[*variant as usize].0),
            Self::Id(id) => IdOr::Id(*id),
            Self::Inline(definition) => IdOr::Inline(definition),
        }
    }
}

#[cfg(test)]
mod variant_tests {
    use super::*;

    #[test]
    fn tracked_variants_follow_registry_order() {
        let mut app = App::new();
        use chunkedge_server_common::{ServerPlugin, ServerSettings};
        app.insert_resource(ServerSettings {
            compression_threshold: chunkedge_protocol::CompressionThreshold(-1),
            ..Default::default()
        });
        app.add_plugins((ServerPlugin, chunkedge_registry::RegistryPlugin));
        let mut codec = app
            .world_mut()
            .resource_mut::<chunkedge_registry::StartupCodec>();
        let entries = codec.registries_mut();
        entries
            .get_mut("minecraft:frog_variant")
            .unwrap()
            .swap(0, 2);
        entries
            .get_mut("minecraft:cat_sound_variant")
            .unwrap()
            .swap(0, 1);
        let paintings = entries.get_mut("minecraft:painting_variant").unwrap();
        let mut custom = paintings[0].clone();
        custom.name = chunkedge_protocol::Ident::new("test:mural").unwrap().into();
        let chunkedge_nbt::Value::Compound(data) = &mut custom.element else {
            unreachable!()
        };
        data.insert("width", 3);
        data.insert("height", 2);
        paintings.insert(0, custom);
        add_tracked_data_systems(&mut app);
        let frog = app
            .world_mut()
            .spawn((frog::Variant(FrogVariant::Cold), TrackedData::default()))
            .id();
        let cat = app
            .world_mut()
            .spawn((
                cat::SoundVariant(CatSoundVariant::Royal),
                TrackedData::default(),
            ))
            .id();
        let painting = app
            .world_mut()
            .spawn((painting::PaintingVariant::default(), TrackedData::default()))
            .id();
        let custom = app
            .world_mut()
            .spawn((
                painting::PaintingVariant(PaintingVariantRef::Id(0.into())),
                TrackedData::default(),
            ))
            .id();
        app.update();
        let initial_id = |entity| {
            app.world()
                .get::<TrackedData>(entity)
                .unwrap()
                .init_data()
                .unwrap()
                .unwrap()[2]
        };
        assert_eq!(initial_id(frog), 2);
        assert_eq!(initial_id(cat), 0);
        // Registered painting IDs are offset by one to allow inline values.
        assert_eq!(initial_id(painting), 2);
        assert_eq!(initial_id(custom), 1);
        let id = app
            .world()
            .get::<painting::PaintingVariant>(custom)
            .unwrap();
        let bounds = hitbox::painting_hitbox(
            &id.0,
            chunkedge_protocol::Direction::South,
            app.world().resource::<VariantTables>(),
        );
        assert_eq!(bounds.max() - bounds.min(), DVec3::new(3.0, 2.0, 0.0625));
        app.world_mut()
            .entity_mut(frog)
            .insert(frog::Variant(FrogVariant::Warm));
        app.update();
        let tracked = app.world().get::<TrackedData>(frog).unwrap();
        assert_eq!(tracked.update_data().unwrap().unwrap()[2], 0);
        assert_eq!(tracked.init_data().unwrap().unwrap()[2], 0);
    }
}
