use std::fmt;
use std::ops::Range;

use bevy_ecs::entity::Entity;
use bytes::BytesMut;
use chunkedge_protocol::encode::{PacketBytes, PacketEncodeError, PacketWriter};
use chunkedge_protocol::{BlockPos, ChunkPos, CompressionThreshold};

use super::{Recipients, Sphere};
use crate::ChunkView;
use crate::layer::bvh::{ChunkBvh, GetChunkPos};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LocalPackets {
    View {
        pos: ChunkPos,
        except: Option<Entity>,
    },
    Sphere(Sphere),
}

impl LocalPackets {
    // The BVH already checked chunk visibility or the sphere's bounding box.
    pub(crate) fn includes(self, entity: Entity, pos: BlockPos) -> bool {
        match self {
            Self::View { except, .. } => except != Some(entity),
            Self::Sphere(area) => area.includes(entity, pos),
        }
    }
}

impl GetChunkPos for LocalPackets {
    fn chunk_pos(&self) -> ChunkPos {
        match *self {
            Self::View { pos, .. } => pos,
            Self::Sphere(area) => area.center.into(),
        }
    }

    fn recipient_bounds(&self) -> Option<(ChunkPos, ChunkPos)> {
        match *self {
            Self::Sphere(area) => Some(area.chunk_bounds()),
            Self::View { .. } => None,
        }
    }
}

pub(crate) enum Delivery<'a, E, P> {
    Event(E, &'a [u8]),
    Packets(P, PacketBytes<'a>),
}

// Entity transitions precede movement packets. Chunk transitions and layer
// despawns follow packets. The sort key also keeps unrelated spans separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind<E, P, F = Option<PacketEncodeError>> {
    BeforePackets(E),
    Packets(P, F),
    AfterPackets(E),
}

#[derive(Clone, Debug)]
struct Message<E, P> {
    kind: Kind<E, P>,
    range: Range<u32>,
}

impl<E: Copy, P: Copy> Message<E, P> {
    fn key(&self) -> Kind<E, P, ()> {
        match self.kind {
            Kind::BeforePackets(event) => Kind::BeforePackets(event),
            Kind::Packets(target, _) => Kind::Packets(target, ()),
            Kind::AfterPackets(event) => Kind::AfterPackets(event),
        }
    }

    fn merge(&mut self, next: &mut Self) {
        self.range.end = next.range.end;
        if let (Kind::Packets(_, first), Kind::Packets(_, later)) = (&mut self.kind, &mut next.kind)
            && first.is_none()
        {
            *first = later.take();
        }
    }

    fn delivery<'a>(&self, ready: &'a [u8]) -> Delivery<'a, E, P> {
        let bytes = &ready[self.range.start as usize..self.range.end as usize];
        match &self.kind {
            Kind::BeforePackets(event) | Kind::AfterPackets(event) => {
                Delivery::Event(*event, bytes)
            }
            Kind::Packets(target, failure) => {
                Delivery::Packets(*target, failure.clone().map_or(Ok(bytes), Err))
            }
        }
    }
}

/// The BVH can rearrange these entries freely. Each index refers to a message
/// in delivery order, independent of the tree's traversal order.
struct LocalEntry {
    index: usize,
    pos: ChunkPos,
    bounds: Option<(ChunkPos, ChunkPos)>,
}

impl LocalEntry {
    fn new(index: usize, target: &impl GetChunkPos) -> Self {
        Self {
            index,
            pos: target.chunk_pos(),
            bounds: target.recipient_bounds(),
        }
    }
}

impl GetChunkPos for LocalEntry {
    fn chunk_pos(&self) -> ChunkPos {
        self.pos
    }

    fn recipient_bounds(&self) -> Option<(ChunkPos, ChunkPos)> {
        self.bounds
    }
}

/// Buffers global and local messages for one tick. Each message refers to a
/// span of staged bytes. Before delivery, [`Self::ready`] puts the messages in
/// order and combines spans with the same key so clients process them once.
/// If a packet fails to encode, all recipients of its span receive the error.
///
/// Global messages go to every viewer of the layer. [`Self::query_local`]
/// selects local messages using the spatial index and visits them in order.
pub(crate) struct Messages<G, L> {
    global: Vec<Message<G, Option<Entity>>>,
    local: Vec<Message<L, LocalPackets>>,
    bvh: ChunkBvh<LocalEntry>,
    staging: BytesMut,
    ready: Vec<u8>,
    is_ready: bool,
}

impl<G, L> Messages<G, L>
where
    G: Copy + Ord,
    L: Copy + Ord + GetChunkPos,
{
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(super) fn send_global(&mut self, event: G) {
        debug_assert!(!self.is_ready);
        let start = self.staging.len() as u32;
        push(&mut self.global, Kind::AfterPackets(event), start..start);
    }

    pub(super) fn send_before_packets(&mut self, event: L, f: impl FnOnce(&mut BytesMut)) {
        self.send_event(Kind::BeforePackets(event), f);
    }

    pub(super) fn send_after_packets(&mut self, event: L, f: impl FnOnce(&mut BytesMut)) {
        self.send_event(Kind::AfterPackets(event), f);
    }

    fn send_event(&mut self, kind: Kind<L, LocalPackets>, f: impl FnOnce(&mut BytesMut)) {
        debug_assert!(!self.is_ready);
        let start = self.staging.len();
        f(&mut self.staging);
        push(
            &mut self.local,
            kind,
            start as u32..self.staging.len() as u32,
        );
    }

    pub(super) fn send_packets<R>(
        &mut self,
        threshold: CompressionThreshold,
        recipients: Recipients,
        except: Option<Entity>,
        f: impl FnOnce(&mut PacketWriter<'_>) -> R,
    ) -> R {
        debug_assert!(!self.is_ready);
        let start = self.staging.len();
        let (result, failure) = PacketWriter::stage(&mut self.staging, threshold, f);
        let range = start as u32..self.staging.len() as u32;
        match recipients {
            Recipients::Global => push(&mut self.global, Kind::Packets(except, failure), range),
            Recipients::View(pos) => push(
                &mut self.local,
                Kind::Packets(LocalPackets::View { pos, except }, failure),
                range,
            ),
            Recipients::Radius { center, radius } => {
                let target = LocalPackets::Sphere(Sphere {
                    center,
                    radius,
                    except,
                });
                push(&mut self.local, Kind::Packets(target, failure), range);
            }
        }
        result
    }
    /// Readies messages to be read by clients.
    pub(crate) fn ready(&mut self) {
        debug_assert!(!self.is_ready);
        self.is_ready = true;

        debug_assert!(self.ready.is_empty());

        self.ready.reserve_exact(self.staging.len());

        fn sort_and_merge<E: Copy + Ord, P: Copy + Ord>(
            msgs: &mut Vec<Message<E, P>>,
            staging: &[u8],
            ready: &mut Vec<u8>,
        ) {
            // Sort must be stable.
            msgs.sort_by_key(Message::key);
            for msg in msgs.iter_mut() {
                let range = &mut msg.range;
                let start = ready.len();
                ready.extend_from_slice(&staging[range.start as usize..range.end as usize]);
                *range = start as u32..ready.len() as u32;
            }
            msgs.dedup_by(|next, current| {
                if current.key() != next.key() {
                    return false;
                }
                current.merge(next);
                true
            });
        }

        sort_and_merge(&mut self.global, &self.staging, &mut self.ready);
        sort_and_merge(&mut self.local, &self.staging, &mut self.ready);
        self.bvh.build(
            self.local
                .iter()
                .enumerate()
                .map(|(index, msg)| match &msg.kind {
                    Kind::BeforePackets(event) | Kind::AfterPackets(event) => {
                        LocalEntry::new(index, event)
                    }
                    Kind::Packets(target, _) => LocalEntry::new(index, target),
                }),
        );
    }

    pub(crate) fn unready(&mut self) {
        assert!(self.is_ready);
        self.is_ready = false;

        self.local.clear();
        self.global.clear();
        self.staging.clear();
        self.ready.clear();
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.global.shrink_to_fit();
        self.local.shrink_to_fit();
        self.bvh.shrink_to_fit();
        self.staging = BytesMut::from(self.staging.as_ref());
        self.ready.shrink_to_fit();
    }

    pub(crate) fn iter_global(&self) -> impl Iterator<Item = Delivery<'_, G, Option<Entity>>> + '_ {
        debug_assert!(self.is_ready);
        self.global.iter().map(|msg| msg.delivery(&self.ready))
    }

    pub(crate) fn query_local<'a, F: FnMut(Delivery<'a, L, LocalPackets>)>(
        &'a self,
        view: ChunkView,
        indices: &mut Vec<usize>,
        mut f: F,
    ) {
        debug_assert!(self.is_ready);
        indices.clear();
        self.bvh.query(view, |entry| indices.push(entry.index));
        indices.sort_unstable();
        for &index in indices.iter() {
            f(self.local[index].delivery(&self.ready));
        }
    }
}

fn push<E: Copy + Eq, P: Copy + Eq>(
    messages: &mut Vec<Message<E, P>>,
    kind: Kind<E, P>,
    range: Range<u32>,
) {
    let mut msg = Message { kind, range };
    // Global and local messages share staging, so only merge adjacent bytes.
    if let Some(prev) = messages.last_mut()
        && prev.key() == msg.key()
        && prev.range.end == msg.range.start
    {
        prev.merge(&mut msg);
    } else {
        messages.push(msg);
    }
}

impl<G, L> Default for Messages<G, L> {
    fn default() -> Self {
        Self {
            global: Default::default(),
            local: Default::default(),
            bvh: Default::default(),
            staging: Default::default(),
            ready: Default::default(),
            is_ready: Default::default(),
        }
    }
}

impl<G, L> fmt::Debug for Messages<G, L>
where
    G: fmt::Debug,
    L: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Messages")
            .field("global", &self.global)
            .field("local", &self.local)
            .field("is_ready", &self.is_ready)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chunkedge_protocol::WritePacket;

    #[test]
    fn local_delivery_order_is_independent_of_chunk_position() {
        let mut messages = Messages::<(), ChunkPos>::new();
        let west = ChunkPos::new(-12, 0);
        let east = ChunkPos::new(12, 0);
        for pos in [east, west] {
            messages.send_after_packets(pos, |b| b.extend_from_slice(b"after"));
            messages.send_packets(
                CompressionThreshold::default(),
                Recipients::View(pos),
                None,
                |w| w.write_packet_bytes(&[1, 42]),
            );
            messages.send_before_packets(pos, |b| b.extend_from_slice(b"before"));
        }
        messages.ready();

        let mut seen = Vec::new();
        let view = ChunkView::new(ChunkPos::default(), 16);
        messages.query_local(view, &mut Vec::new(), |msg| match msg {
            Delivery::Event(pos, b"before") => seen.push(("before", pos)),
            Delivery::Packets(LocalPackets::View { pos, .. }, Ok([1, 42])) => {
                seen.push(("packet", pos))
            }
            Delivery::Event(pos, b"after") => seen.push(("after", pos)),
            _ => panic!(),
        });
        assert_eq!(
            seen,
            [
                ("before", west),
                ("before", east),
                ("packet", west),
                ("packet", east),
                ("after", west),
                ("after", east),
            ]
        );
    }

    #[test]
    fn interleaved_messages_keep_separate_bytes() {
        let mut messages = Messages::<(), ChunkPos>::new();
        let pos = ChunkPos::new(-32, -55);
        let threshold = CompressionThreshold::default();
        for i in [0, 1] {
            messages.send_packets(threshold, Recipients::Global, None, |w| {
                w.write_packet_bytes(&[1, 42 + i])
            });
            messages.send_after_packets(pos, |b| b.extend_from_slice(&[i]));
        }
        messages.ready();

        let mut global = messages.iter_global();
        assert!(matches!(
            global.next(),
            Some(Delivery::Packets(None, Ok([1, 42, 1, 43])))
        ));
        assert!(global.next().is_none());
        let mut local = Vec::new();
        messages.query_local(ChunkView::new(pos, 2), &mut Vec::new(), |msg| {
            let Delivery::Event(_, bytes) = msg else {
                panic!()
            };
            local.extend_from_slice(bytes);
        });
        assert_eq!(local, [0, 1]);
    }

    #[test]
    fn failed_packets_survive_merging_without_affecting_events() {
        let mut messages = Messages::<(), ChunkPos>::new();
        let pos = ChunkPos::new(0, 0);
        let fail = |writer: &mut PacketWriter| {
            writer.write_packet_batch(Err(anyhow::anyhow!("failed packet").into()));
        };
        let threshold = CompressionThreshold::default();
        messages.send_packets(threshold, Recipients::Global, None, |w| {
            w.write_packet_bytes(&[1])
        });
        messages.send_packets(
            threshold,
            Recipients::Global,
            Some(Entity::PLACEHOLDER),
            |w| w.write_packet_bytes(&[2]),
        );
        messages.send_packets(threshold, Recipients::Global, None, fail);
        messages.send_packets(threshold, Recipients::View(pos), None, fail);
        messages.send_before_packets(pos, |b| b.extend_from_slice(&[3]));
        messages.send_packets(threshold, Recipients::View(pos), None, |w| {
            w.write_packet_bytes(&[4])
        });
        messages.ready();

        {
            let mut packets = messages.iter_global();
            assert!(matches!(
                packets.next(),
                Some(Delivery::Packets(None, Err(_)))
            ));
            assert!(matches!(
                packets.next(),
                Some(Delivery::Packets(Some(_), Ok([2])))
            ));
            assert!(packets.next().is_none())
        };
        let mut seen = Vec::new();
        messages.query_local(ChunkView::new(pos, 2), &mut Vec::new(), |msg| match msg {
            Delivery::Event(_, [3]) => seen.push("event"),
            Delivery::Packets(_, Err(_)) => seen.push("failure"),
            _ => panic!(),
        });
        assert_eq!(seen, ["event", "failure"]);

        messages.unready();
        messages.send_packets(threshold, Recipients::Global, None, |w| {
            w.write_packet_bytes(&[4])
        });
        messages.ready();
        assert!(matches!(
            messages.iter_global().next(),
            Some(Delivery::Packets(None, Ok([4])))
        ));
    }
}
