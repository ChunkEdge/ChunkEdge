use bytes::BytesMut;
use core::fmt;
use std::ops::Range;

use chunkedge_protocol::encode::{PacketBytes, PacketEncodeError, PacketWriter};
use chunkedge_protocol::{ChunkPos, CompressionThreshold};

use crate::ChunkView;
use crate::layer::bvh::{ChunkBvh, GetChunkPos};

#[derive(Clone, Debug)]
struct Span {
    range: Range<u32>,
    failure: Option<PacketEncodeError>,
}

impl Span {
    fn merge(&mut self, next: &mut Self) {
        self.range.end = next.range.end;
        if self.failure.is_none() {
            self.failure = next.failure.take();
        }
    }
}

/// A message buffer of global messages (`G`) and local messages (`L`) meant for
/// consumption by clients. Local messages are those that have some spatial
/// component to them and implement the [`GetChunkPos`] trait. Local messages
/// are placed in a bounding volume hierarchy for fast queries via
/// [`Self::query_local`]. Global messages do not necessarily have a spatial
/// component and all globals will be visited when using [`Self::iter_global`].
///
/// Every message is associated with an arbitrary span of bytes. The meaning of
/// the bytes is whatever the message needs it to be. If any packet in a span
/// fails to encode, the merged message carries the failure to every recipient.
///
/// At the end of the tick and before clients have access to the buffer, all
/// messages are sorted and then deduplicated by concatenating byte spans
/// together. This is done for a couple of reasons:
/// - Messages may rely on sorted message order for correctness, like in the
///   case of entity spawn & despawn messages. Sorting also makes deduplication
///   easy.
/// - Deduplication reduces the total number of messages that all clients must
///   examine. Consider the case of a message such as "send all clients in view
///   of this chunk position these packet bytes". If two of these messages have
///   the same chunk position, then they can just be combined together.
pub struct Messages<G, L> {
    global: Vec<(G, Span)>,
    local: Vec<(L, Span)>,
    bvh: ChunkBvh<MessagePair<L>>,
    staging: BytesMut,
    ready: Vec<u8>,
    is_ready: bool,
}

impl<G, L> Messages<G, L>
where
    G: Clone + Ord,
    L: Clone + Ord + GetChunkPos,
{
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn send_global(&mut self, msg: G, f: impl FnOnce(&mut BytesMut)) {
        debug_assert!(!self.is_ready);
        let start = self.staging.len();
        f(&mut self.staging);
        push(
            &mut self.global,
            msg,
            start as u32..self.staging.len() as u32,
            None,
        );
    }

    pub(crate) fn send_local(&mut self, msg: L, f: impl FnOnce(&mut BytesMut)) {
        debug_assert!(!self.is_ready);
        let start = self.staging.len();
        f(&mut self.staging);
        push(
            &mut self.local,
            msg,
            start as u32..self.staging.len() as u32,
            None,
        );
    }

    pub(super) fn send_local_packets<R>(
        &mut self,
        msg: L,
        threshold: CompressionThreshold,
        f: impl FnOnce(&mut PacketWriter) -> R,
    ) -> R {
        debug_assert!(!self.is_ready);
        let start = self.staging.len();
        let (result, failure) = PacketWriter::stage(&mut self.staging, threshold, f);
        push(
            &mut self.local,
            msg,
            start as u32..self.staging.len() as u32,
            failure,
        );
        result
    }

    pub(super) fn send_global_packets<R>(
        &mut self,
        msg: G,
        threshold: CompressionThreshold,
        f: impl FnOnce(&mut PacketWriter) -> R,
    ) -> R {
        debug_assert!(!self.is_ready);
        let start = self.staging.len();
        let (result, failure) = PacketWriter::stage(&mut self.staging, threshold, f);
        push(
            &mut self.global,
            msg,
            start as u32..self.staging.len() as u32,
            failure,
        );
        result
    }

    /// Readies messages to be read by clients.
    pub(crate) fn ready(&mut self) {
        debug_assert!(!self.is_ready);
        self.is_ready = true;

        debug_assert!(self.ready.is_empty());

        self.ready.reserve_exact(self.staging.len());

        fn sort_and_merge<M: Clone + Ord>(
            msgs: &mut Vec<(M, Span)>,
            staging: &[u8],
            ready: &mut Vec<u8>,
        ) {
            // Sort must be stable.
            msgs.sort_by_key(|(msg, _)| msg.clone());

            for (_, span) in msgs.iter_mut() {
                let range = &mut span.range;
                let start = ready.len();
                ready.extend_from_slice(&staging[range.start as usize..range.end as usize]);
                *range = start as u32..ready.len() as u32;
            }

            msgs.dedup_by(|(right, next), (left, current)| {
                if left != right {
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
                .cloned()
                .map(|(msg, span)| MessagePair { msg, span }),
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

    fn bytes(&self, span: &Span) -> PacketBytes<'_> {
        match &span.failure {
            Some(err) => Err(err.clone()),
            None => Ok(&self.ready[span.range.start as usize..span.range.end as usize]),
        }
    }

    pub fn iter_global(&self) -> impl Iterator<Item = (G, PacketBytes<'_>)> + '_ {
        debug_assert!(self.is_ready);
        self.global
            .iter()
            .map(|(msg, span)| (msg.clone(), self.bytes(span)))
    }

    pub fn query_local<'a, F: FnMut(L, PacketBytes<'a>)>(&'a self, view: ChunkView, mut f: F) {
        debug_assert!(self.is_ready);
        self.bvh
            .query(view, |pair| f(pair.msg.clone(), self.bytes(&pair.span)));
    }
}

fn push<M: Eq>(
    messages: &mut Vec<(M, Span)>,
    msg: M,
    range: Range<u32>,
    failure: Option<PacketEncodeError>,
) {
    let mut span = Span { range, failure };
    // Global and local messages share staging, so only merge adjacent bytes.
    if let Some((prev, a)) = messages.last_mut()
        && *prev == msg
        && a.range.end == span.range.start
    {
        a.merge(&mut span);
    } else {
        messages.push((msg, span));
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

#[derive(Debug)]
struct MessagePair<M> {
    msg: M,
    span: Span,
}

impl<M: GetChunkPos> GetChunkPos for MessagePair<M> {
    fn chunk_pos(&self) -> ChunkPos {
        self.msg.chunk_pos()
    }

    fn recipient_bounds(&self) -> Option<(ChunkPos, ChunkPos)> {
        self.msg.recipient_bounds()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
    struct DummyLocal;

    impl GetChunkPos for DummyLocal {
        fn chunk_pos(&self) -> ChunkPos {
            unimplemented!()
        }
    }

    #[test]
    fn interleaved_messages_keep_separate_bytes() {
        let mut messages = Messages::<(), ChunkPos>::new();
        let pos = ChunkPos::new(-32, -55);
        messages.send_global((), |b| b.extend_from_slice(&[1, 42]));
        messages.send_local(pos, |b| b.extend_from_slice(&[0]));
        messages.send_global((), |b| b.extend_from_slice(&[1, 43]));
        messages.send_local(pos, |b| b.extend_from_slice(&[1]));
        messages.ready();

        let mut global = messages.iter_global();
        assert_eq!(global.next().unwrap().1.unwrap(), &[1, 42, 1, 43]);
        assert!(global.next().is_none());
        let mut local = Vec::new();
        messages.query_local(ChunkView::new(pos, 2), |_, range| {
            local.extend_from_slice(range.unwrap());
        });
        assert_eq!(local, [0, 1]);
    }

    #[test]
    fn failed_spans_survive_sorting_and_merging_for_one_tick() {
        use chunkedge_protocol::WritePacket;

        let mut messages = Messages::<u8, ChunkPos>::new();
        let pos = ChunkPos::new(0, 0);
        let fail = |writer: &mut PacketWriter| {
            writer.write_packet_batch(Err(anyhow::anyhow!("failed packet").into()));
        };
        let threshold = CompressionThreshold::default();
        messages.send_global(0, |b| b.extend_from_slice(&[1]));
        messages.send_global(1, |b| b.extend_from_slice(&[2]));
        messages.send_global_packets(0, threshold, fail);
        messages.send_local_packets(pos, threshold, fail);
        messages.send_local(pos, |b| b.extend_from_slice(&[3]));
        messages.ready();

        {
            let mut packets = messages.iter_global();
            assert!(packets.next().unwrap().1.is_err());
            assert_eq!(packets.next().unwrap().1.unwrap(), &[2]);
            assert!(packets.next().is_none())
        };
        let mut failures = 0;
        messages.query_local(ChunkView::new(pos, 2), |_, payload| {
            assert!(payload.is_err());
            failures += 1;
        });
        assert_eq!(failures, 1);

        messages.unready();
        messages.send_global(0, |b| b.extend_from_slice(&[4]));
        messages.ready();
        assert_eq!(messages.iter_global().next().unwrap().1.unwrap(), &[4]);
    }

    #[test]
    fn send_global_message() {
        #[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
        enum TestMsg {
            Foo,
            Bar,
        }

        let mut messages = Messages::<TestMsg, DummyLocal>::new();

        messages.send_global(TestMsg::Foo, |b| b.extend_from_slice(&[1, 2, 3]));
        messages.send_global(TestMsg::Bar, |b| b.extend_from_slice(&[4, 5, 6]));
        messages.send_global(TestMsg::Foo, |b| b.extend_from_slice(&[7, 8, 9]));

        messages.ready();

        for (msg, range) in messages.iter_global() {
            match msg {
                TestMsg::Foo => assert_eq!(range.unwrap(), &[1, 2, 3, 7, 8, 9]),
                TestMsg::Bar => assert_eq!(range.unwrap(), &[4, 5, 6]),
            }
        }

        messages.unready();
    }
}
