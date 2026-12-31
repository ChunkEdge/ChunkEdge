use std::borrow::Cow;
use std::hint::black_box;

use chunkedge::prelude::*;
use chunkedge::protocol::decode::PacketDecoder;
use chunkedge::protocol::encode::{PacketBatch, PacketEncoder, PacketWriter, WritePacket};
use chunkedge::protocol::packets::play::level_chunk_with_light_s2c::{HeightMap, HeightMapKind};
use chunkedge::protocol::packets::play::{AddEntityS2c, LevelChunkWithLightS2c, TabListS2c};
use chunkedge::protocol::{ByteAngle, FixedArray, IntoTextComponent, VarInt, VariableBitSet};
use chunkedge::text::IntoText;
use chunkedge_server::CompressionThreshold;
use divan::Bencher;

pub(crate) fn setup<'a>() -> (
    PacketEncoder,
    LevelChunkWithLightS2c<'a>,
    TabListS2c<'a>,
    AddEntityS2c,
) {
    let encoder = PacketEncoder::new();

    const BLOCKS_AND_BIOMES: [u8; 2000] = [0x80; 2000];
    static SKY_LIGHT_ARRAYS: [FixedArray<u8, 2048>; 26] = [FixedArray([0xff; 2048]); 26];

    let chunk_data_packet = LevelChunkWithLightS2c {
        pos: ChunkPos::new(123, 456),
        heightmaps: Cow::Owned(vec![HeightMap {
            kind: HeightMapKind::MotionBlocking,
            data: vec![123; 256],
        }]),
        blocks_and_biomes: BLOCKS_AND_BIOMES.as_slice().into(),
        block_entities: Cow::Borrowed(&[]),
        sky_light_mask: Cow::Owned(VariableBitSet::default()),
        block_light_mask: Cow::Owned(VariableBitSet::default()),
        empty_sky_light_mask: Cow::Owned(VariableBitSet::default()),
        empty_block_light_mask: Cow::Owned(VariableBitSet::default()),
        sky_light_arrays: Cow::Borrowed(SKY_LIGHT_ARRAYS.as_slice()),
        block_light_arrays: Cow::Borrowed(&[]),
    };

    let player_list_header_packet = TabListS2c {
        header: ("this".italic() + " is the " + "header".bold().color(Color::RED))
            .into_cow_text_component(),
        footer: ("this".italic()
            + " is the "
            + "footer".bold().color(Color::BLUE)
            + ". I am appending some extra text so that the packet goes over the compression \
               threshold.")
            .into_cow_text_component(),
    };

    let spawn_entity_packet = AddEntityS2c {
        entity_id: VarInt(1234),
        object_uuid: Default::default(),
        kind: VarInt(5),
        position: DVec3::new(123.0, 456.0, 789.0),
        pitch: ByteAngle(200),
        yaw: ByteAngle(100),
        head_yaw: ByteAngle(50),
        data: VarInt(i32::MIN),
        velocity: DVec3::new(0.0015, 0.00425, 0.007),
    };

    (
        encoder,
        chunk_data_packet,
        player_list_header_packet,
        spawn_entity_packet,
    )
}
#[divan::bench]
fn encode_chunk_data(bencher: Bencher) {
    let (mut encoder, chunk_data_packet, _, _) = setup();
    bencher.bench_local(|| {
        let encoder = black_box(&mut encoder);

        encoder.clear();
        encoder.append_packet(&chunk_data_packet).unwrap();

        black_box(encoder);
    });
}

#[divan::bench]
fn encode_player_list_header(bencher: Bencher) {
    let (mut encoder, _, player_list_header_packet, _) = setup();
    bencher.bench_local(|| {
        let encoder = black_box(&mut encoder);

        encoder.clear();
        encoder.append_packet(&player_list_header_packet).unwrap();

        black_box(encoder);
    });
}

#[divan::bench]
fn encode_spawn_entity(bencher: Bencher) {
    let (mut encoder, _, _, spawn_entity_packet) = setup();
    bencher.bench_local(|| {
        let encoder = black_box(&mut encoder);

        encoder.clear();
        encoder.append_packet(&spawn_entity_packet).unwrap();

        black_box(encoder);
    });
}

#[divan::bench]
fn encode_chunk_data_compressed(bencher: Bencher) {
    let (mut encoder, chunk_data_packet, _, _) = setup();
    encoder.set_compression(CompressionThreshold(-1));

    bencher.bench_local(|| {
        let encoder = black_box(&mut encoder);

        encoder.clear();
        encoder.append_packet(&chunk_data_packet).unwrap();

        black_box(encoder);
    });
}

#[divan::bench]
fn encode_player_list_header_compressed(bencher: Bencher) {
    let (mut encoder, _, player_list_header_packet, _) = setup();
    encoder.set_compression(CompressionThreshold(-1));

    bencher.bench_local(|| {
        let encoder = black_box(&mut encoder);

        encoder.clear();
        encoder.append_packet(&player_list_header_packet).unwrap();

        black_box(encoder);
    });
}

#[divan::bench]
fn encode_spawn_entity_compressed(bencher: Bencher) {
    let (mut encoder, _, _, spawn_entity_packet) = setup();
    encoder.set_compression(CompressionThreshold(-1));

    bencher.bench_local(|| {
        let encoder = black_box(&mut encoder);

        encoder.clear();
        encoder.append_packet(&spawn_entity_packet).unwrap();

        black_box(encoder);
    });
}

#[divan::bench]
fn decode_chunk_data(bencher: Bencher) {
    let (_, chunk_data_packet, _, _) = setup();

    let mut decoder = PacketDecoder::new();
    let mut packet_buf = PacketBatch::default();

    PacketWriter::new(&mut packet_buf, CompressionThreshold(-1)).write_packet(&chunk_data_packet);
    bencher.bench_local(|| {
        let decoder = black_box(&mut decoder);

        decoder.queue_slice(packet_buf.as_bytes().unwrap());
        decoder
            .try_next_packet()
            .unwrap()
            .unwrap()
            .decode::<LevelChunkWithLightS2c>()
            .unwrap();

        black_box(decoder);
    });
}

#[divan::bench]
fn decode_player_list_header(bencher: Bencher) {
    let (_, _, player_list_header_packet, _) = setup();

    let mut decoder = PacketDecoder::new();
    let mut packet_buf = PacketBatch::default();

    PacketWriter::new(&mut packet_buf, CompressionThreshold(-1))
        .write_packet(&player_list_header_packet);
    bencher.bench_local(move || {
        let decoder = black_box(&mut decoder);

        decoder.queue_slice(packet_buf.as_bytes().unwrap());
        decoder
            .try_next_packet()
            .unwrap()
            .unwrap()
            .decode::<TabListS2c>()
            .unwrap();

        black_box(decoder);
    });
}

#[divan::bench]
fn decode_entity_spawn(bencher: Bencher) {
    let (_, _, _, spawn_entity_packet) = setup();

    let mut decoder = PacketDecoder::new();
    let mut packet_buf = PacketBatch::default();

    PacketWriter::new(&mut packet_buf, CompressionThreshold(-1)).write_packet(&spawn_entity_packet);
    bencher.bench_local(|| {
        let decoder = black_box(&mut decoder);

        decoder.queue_slice(packet_buf.as_bytes().unwrap());
        decoder
            .try_next_packet()
            .unwrap()
            .unwrap()
            .decode::<AddEntityS2c>()
            .unwrap();

        black_box(decoder);
    });
}

#[divan::bench]
fn decode_chunk_data_compressed(bencher: Bencher) {
    let (_, chunk_data_packet, _, _) = setup();

    let mut decoder = PacketDecoder::new();
    let mut packet_buf = PacketBatch::default();

    decoder.set_compression(256.into());

    PacketWriter::new(&mut packet_buf, 256.into()).write_packet(&chunk_data_packet);

    bencher.bench_local(|| {
        let decoder = black_box(&mut decoder);

        decoder.queue_slice(packet_buf.as_bytes().unwrap());
        decoder
            .try_next_packet()
            .unwrap()
            .unwrap()
            .decode::<LevelChunkWithLightS2c>()
            .unwrap();

        black_box(decoder);
    });
}

#[divan::bench]
fn decode_player_list_header_compressed(bencher: Bencher) {
    let (_, _, player_list_header_packet, _) = setup();

    let mut decoder = PacketDecoder::new();
    let mut packet_buf = PacketBatch::default();

    decoder.set_compression(256.into());

    PacketWriter::new(&mut packet_buf, 256.into()).write_packet(&player_list_header_packet);

    bencher.bench_local(|| {
        let decoder = black_box(&mut decoder);

        decoder.queue_slice(packet_buf.as_bytes().unwrap());
        decoder
            .try_next_packet()
            .unwrap()
            .unwrap()
            .decode::<TabListS2c>()
            .unwrap();

        black_box(decoder);
    });
}

#[divan::bench]
fn decode_spawn_data_compressed(bencher: Bencher) {
    let (_, _, _, spawn_entity_packet) = setup();

    let mut decoder = PacketDecoder::new();
    let mut packet_buf = PacketBatch::default();

    decoder.set_compression(256.into());
    PacketWriter::new(&mut packet_buf, 256.into()).write_packet(&spawn_entity_packet);

    bencher.bench_local(|| {
        let decoder = black_box(&mut decoder);

        decoder.queue_slice(packet_buf.as_bytes().unwrap());
        decoder
            .try_next_packet()
            .unwrap()
            .unwrap()
            .decode::<AddEntityS2c>()
            .unwrap();

        black_box(decoder);
    });
}
