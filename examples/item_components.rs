use chunkedge::entity::attributes::{EntityAttribute, EntityAttributeOperation};
use chunkedge::item::{
    AttributeModifier, AttributeSlot, ConsumableAnimation, EquipSlot, ItemComponent,
    ResolvableProfile, SoundEventDefinition,
};
use chunkedge::prelude::*;
use chunkedge::protocol::IntoTextComponent;
use chunkedge::registry::RegistryCodec;
use chunkedge_binary::{IdOr, VarInt};

fn main() {
    App::new()
        .add_plugins(DefaultPlugins)
        .add_systems(Startup, setup)
        .add_systems(Update, (init_clients, despawn_disconnected_clients))
        .run();
}

fn setup(
    mut commands: Commands,
    server: Res<Server>,
    dimensions: Res<DimensionTypeRegistry>,
    biomes: Res<BiomeRegistry>,
) {
    let mut layer = LayerBundle::new(ident!("overworld"), &dimensions, &biomes, &server);

    for z in -5..5 {
        for x in -5..5 {
            layer.chunk.insert_chunk([x, z], UnloadedChunk::new());
        }
    }

    for z in -25..25 {
        for x in -25..25 {
            layer.chunk.set_block([x, 64, z], BlockState::GRASS_BLOCK);
        }
    }

    commands.spawn(layer);
}

fn init_clients(
    mut clients: Query<
        (
            &mut EntityLayerId,
            &mut VisibleChunkLayer,
            &mut VisibleEntityLayers,
            &mut Position,
            &mut GameMode,
            &mut Inventory,
        ),
        Added<Client>,
    >,
    layers: Query<Entity, With<ChunkLayer>>,
    registry_codec: Res<RegistryCodec>,
) {
    for (
        mut layer_id,
        mut visible_chunk_layer,
        mut visible_entity_layers,
        mut pos,
        mut game_mode,
        mut inventory,
    ) in &mut clients
    {
        let layer = layers.single().unwrap();

        layer_id.0 = layer;
        visible_chunk_layer.0 = layer;
        visible_entity_layers.0.insert(layer);
        pos.set([0.5, 65.0, 0.5]);
        *game_mode = GameMode::Survival;

        inventory.set_slot(
            36,
            ItemStack::new(ItemKind::IronSword, 1).with_components(vec![
                ItemComponent::Unbreakable,
                ItemComponent::ItemName(
                    "This sword is unbreakable and does 100 damage".into_text_component(),
                ),
                ItemComponent::Lore(vec!["Very epic".into_text_component()]),
                ItemComponent::AttributeModifiers {
                    modifiers: vec![AttributeModifier {
                        attribute_id: EntityAttribute::AttackDamage.into(),
                        modifier_id: ident!("my_custom_damage").into(),
                        operation: EntityAttributeOperation::Add,
                        value: 100.0,
                        slot: AttributeSlot::MainHand,
                        display: Default::default(),
                    }],
                },
            ]),
        );

        inventory.set_slot(
            37,
            ItemStack::new(ItemKind::IronIngot, 99).with_components(vec![
                ItemComponent::MaxStackSize(99.into()),
                ItemComponent::ItemName("This item stacks to 99".into_text_component()),
            ]),
        );

        inventory.set_slot(
            38,
            ItemStack::new(ItemKind::Glass, 1).with_components(vec![
                ItemComponent::ItemName("You can put this on your head".into_text_component()),
                ItemComponent::Equippable {
                    slot: EquipSlot::Head,
                    // The component itself does not actually play the sound,
                    // It just acts as a data marker.
                    equip_sound: Some(IdOr::Inline(SoundEventDefinition {
                        sound: ident!("minecraft:entity.arrow.hit").into(),
                        range: None,
                    })),
                    model: None,
                    camera_overlay: None,
                    allowed_entities: None,
                    dispensable: true,
                    swappable: true,
                    damage_on_hurt: false,
                    equip_on_interact: false,
                    can_be_sheared: false,
                    shearing_sound: Some(IdOr::Inline(SoundEventDefinition {
                        sound: ident!("minecraft:item.shears.snip").into(),
                        range: None,
                    })),
                },
            ]),
        );

        inventory.set_slot(
            39,
            ItemStack::new(ItemKind::LeatherChestplate, 1).with_components(vec![
                ItemComponent::ItemName(
                    "Dyed leather chestplate with enchantments".into_text_component(),
                ),
                ItemComponent::DyedColor { color: 0xff0000 },
                ItemComponent::Enchantments(vec![
                    // Dynamic registry IDs follow the registry sent to the client.
                    (
                        RegistryId::new(
                            registry_codec
                                .registry(ident!("enchantment"))
                                .iter()
                                .position(|value| value.name == ident!("protection"))
                                .expect("protection enchantment")
                                as i32,
                        ),
                        VarInt(4),
                    ),
                ]),
            ]),
        );

        inventory.set_slot(
            40,
            ItemStack::new(ItemKind::Compass, 1).with_components(vec![
                ItemComponent::ItemName("This compass spins randomly".into_text_component()),
                ItemComponent::LodestoneTracker {
                    target: None,   /* `None` makes the compass spin, provide a position so it
                                     * points towards it. */
                    tracked: false, // If the component gets removed if the lodestone is broken.
                },
            ]),
        );

        inventory.set_slot(
            41,
            ItemStack::new(ItemKind::PlayerHead, 1).with_components(vec![ItemComponent::Profile(
                ResolvableProfile {
                    name: Some("Notch".to_owned()),
                    id: None,
                    properties: Vec::new(),
                    ..Default::default()
                },
            )]),
        );

        inventory.set_slot(
            42,
            ItemStack::new(ItemKind::Anvil, 1).with_components(vec![
                ItemComponent::ItemName("Eat me!".into_text_component()),
                ItemComponent::Lore(vec!["Rich in iron".into_text_component()]),
                ItemComponent::Consumable {
                    consume_seconds: 3.0,
                    animation: ConsumableAnimation::Eat,
                    sound: Some(IdOr::Inline(SoundEventDefinition {
                        sound: ident!("minecraft:block.anvil.use").into(),
                        range: None,
                    })),
                    has_consume_particles: true,
                    effects: Vec::new(),
                },
            ]),
        );

        inventory.set_slot(
            43,
            ItemStack::new(ItemKind::EnchantedBook, 1).with_components(vec![
                ItemComponent::StoredEnchantments(vec![(
                    RegistryId::new(
                        registry_codec
                            .registry(ident!("enchantment"))
                            .iter()
                            .position(|value| value.name == ident!("mending"))
                            .expect("mending enchantment") as i32,
                    ),
                    VarInt(1),
                )]),
            ]),
        );
    }
}
