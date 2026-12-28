use bevy_ecs::prelude::*;
use chunkedge_binary::{Encode, VarInt};
use chunkedge_protocol::{
    Packet,
    encode::{PacketEncodeError, WritePacket},
    packets::play::SetEntityDataS2c,
};

/// Cache for all the tracked data of an entity. Used for the
/// [`SetEntityDataS2c`] packet.
#[derive(Component, Default, Debug)]
pub struct TrackedData {
    init_data: Vec<u8>,
    /// A map of tracked data indices to the byte length of the entry in
    /// `init_data`.
    init_entries: Vec<(u8, u32)>,
    init_errors: Vec<(u8, PacketEncodeError)>,
    update_data: Vec<u8>,
    update_error: Option<PacketEncodeError>,
}

impl TrackedData {
    /// Returns initial tracked data for the entity, ready to be sent in the
    /// [`SetEntityDataS2c`] packet. This is used when the entity
    /// enters the view of a client.
    pub fn init_data(&self) -> Result<Option<&[u8]>, &PacketEncodeError> {
        if let Some((_, err)) = self.init_errors.first() {
            return Err(err);
        }
        Ok((self.init_data.len() > 1).then_some(&self.init_data))
    }

    pub fn write_init<W: WritePacket>(&self, writer: &mut W, entity_id: VarInt) {
        write_data(writer, entity_id, self.init_data());
    }

    /// Contains updated tracked data for the entity, ready to be sent in the
    /// [`SetEntityDataS2c`] packet. This is used when tracked
    /// data is changed and the client is already in view of the entity.
    pub fn update_data(&self) -> Result<Option<&[u8]>, &PacketEncodeError> {
        if let Some(err) = self.update_error.as_ref() {
            return Err(err);
        }
        Ok((self.update_data.len() > 1).then_some(&self.update_data))
    }

    pub fn write_update<W: WritePacket>(&self, writer: &mut W, entity_id: VarInt) {
        write_data(writer, entity_id, self.update_data());
    }

    pub fn insert_init_value<V: Encode>(&mut self, index: u8, type_id: u8, value: V) {
        match append(&mut self.init_data, index, type_id, value) {
            Ok(len) => {
                self.remove_init_value(index);
                self.init_entries.push((index, len));
            }
            Err(err) => {
                self.init_errors.retain(|(idx, _)| *idx != index);
                self.init_errors.push((index, err));
            }
        }
    }

    pub fn remove_init_value(&mut self, index: u8) -> bool {
        let previous_errors = self.init_errors.len();
        self.init_errors.retain(|(idx, _)| *idx != index);
        let mut start = 0;

        for (pos, &(idx, len)) in self.init_entries.iter().enumerate() {
            if idx == index {
                let end = start + len as usize;

                self.init_data.drain(start..end);
                self.init_entries.remove(pos);

                return true;
            }

            start += len as usize;
        }

        self.init_errors.len() != previous_errors
    }

    pub fn append_update_value<V: Encode>(&mut self, index: u8, type_id: u8, value: V) {
        if self.update_error.is_none() {
            self.update_error = append(&mut self.update_data, index, type_id, value).err();
        }
    }

    pub fn clear_update_values(&mut self) {
        self.update_data.clear();
        self.update_error = None;
    }
}

/// Restore the previous terminator even if a nested field failed partway through.
fn append<V: Encode>(
    buf: &mut Vec<u8>,
    index: u8,
    type_id: u8,
    value: V,
) -> Result<u32, PacketEncodeError> {
    debug_assert_ne!(index, 0xff, "index of 0xff is reserved for the terminator");
    let terminated = buf.pop().is_some();
    let start = buf.len();
    buf.extend_from_slice(&[index, type_id]);
    if let Err(err) = value.encode(&mut *buf) {
        buf.truncate(start);
        if terminated {
            buf.push(0xff);
        }
        return Err(err.context(SetEntityDataS2c::NAME).into());
    }
    let len = buf.len() - start;
    buf.push(0xff);
    Ok(len as u32)
}

fn write_data<W: WritePacket>(
    writer: &mut W,
    entity_id: VarInt,
    data: Result<Option<&[u8]>, &PacketEncodeError>,
) {
    match data {
        Ok(Some(bytes)) => writer.write_packet(&SetEntityDataS2c {
            entity_id,
            tracked_values: bytes.into(),
        }),
        Ok(None) => {}
        Err(err) => writer.write_packet_batch(Err(err.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_nbt_text_invalidates_init_and_unrelated_updates() {
        use chunkedge_binary::IntoTextComponent;
        use chunkedge_protocol::PacketEncoder;

        let mut td = TrackedData::default();
        let text = "a".repeat(65536).into_text_component();
        td.insert_init_value(0, 0, 1_u8);
        td.insert_init_value(2, 5, &text);
        td.append_update_value(0, 0, 1_u8);
        td.append_update_value(2, 5, &text);
        td.append_update_value(3, 0, 2_u8);

        let mut encoder = PacketEncoder::new();
        td.write_init(&mut encoder, VarInt(1));
        assert!(encoder.take().is_err());
        encoder.clear();
        td.write_update(&mut encoder, VarInt(1));
        assert!(encoder.take().is_err());
    }

    #[test]
    fn oversized_command_name_reaches_the_packet_writer() {
        use crate::minecart_command_block::CommandName;
        use chunkedge_protocol::PacketEncoder;
        let mut app = bevy_app::App::new();
        crate::add_tracked_data_systems(&mut app);
        let entity = app
            .world_mut()
            .spawn((CommandName("old".into()), TrackedData::default()))
            .id();
        app.update();
        app.world_mut()
            .entity_mut(entity)
            .insert(CommandName("a".repeat(32768)));
        app.update();
        let td = app.world().get::<TrackedData>(entity).unwrap();
        let mut encoder = PacketEncoder::new();
        let check_bound = |err: PacketEncodeError| {
            let bound = err
                .0
                .downcast_ref::<chunkedge_binary::BoundExceeded>()
                .unwrap();
            assert_eq!((bound.size, bound.limit), (32768, 32767));
        };
        td.write_init(&mut encoder, VarInt(1));
        check_bound(encoder.take().unwrap_err());
        encoder.clear();
        td.write_update(&mut encoder, VarInt(1));
        check_bound(encoder.take().unwrap_err());
    }

    #[test]
    fn oversized_tracked_string_invalidates_both_caches_until_repaired() {
        let mut td = TrackedData::default();
        td.insert_init_value(13, 4, "old");
        td.append_update_value(13, 4, "old");
        let old = td.init_data.clone();
        let oversized = "a".repeat(32768);
        td.insert_init_value(13, 4, &oversized);
        td.append_update_value(13, 4, &oversized);
        assert!(td.init_data().is_err());
        assert!(td.update_data().is_err());
        assert_eq!(td.init_data, old);
        assert_eq!(td.update_data, old);

        td.clear_update_values();
        td.insert_init_value(13, 4, "ok");
        assert!(td.update_data().unwrap().is_none());
        assert_eq!(
            td.init_data().unwrap().unwrap(),
            &[13, 4, 2, b'o', b'k', 255]
        );
    }

    #[test]
    fn insert_remove_init_tracked_data() {
        let mut td = TrackedData::default();

        td.insert_init_value(0, 3, "foo");
        td.insert_init_value(10, 6, "bar");
        td.insert_init_value(5, 9, "baz");

        assert!(td.remove_init_value(10));
        assert!(!td.remove_init_value(10));

        // Insertion overwrites value at index 0.
        td.insert_init_value(0, 64, "quux");

        assert!(td.remove_init_value(0));
        assert!(td.remove_init_value(5));

        assert!(td.init_data.as_slice().is_empty() || td.init_data.as_slice() == [0xff]);
        assert!(td.init_data().unwrap().is_none());

        assert!(td.update_data.is_empty());
    }
}
