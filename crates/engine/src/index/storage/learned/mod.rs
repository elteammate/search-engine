//! SIMD model/residual pages shared by disk storage and resident experiments.
//!
//! Short lists use consecutive four-byte IDs, with no page reservation. Longer
//! lists use 4 KiB pages: 16-byte header, 28-byte segment descriptors, then
//! SIMD-packed residuals. Prediction is floor(slope * ordinal / 2^16) + intercept.
//! Counts are explicit, including zero-bit segments. The crate-backed decoder does
//! not require aligned memory and decodes at most 128 IDs at a time.
//! Delta segments (at most 128 IDs) are both a fallback and a benchmark baseline.
//!
//! EncodedList provides standalone resident frames for codec experiments.
//! Production files use these pages through storage::compressed and have their
//! own directory/maxima regions. Disk payloads are trusted during queries;
//! standalone resident frames are validated at initialization.
//! Each model covers at most 16,384 IDs; each page at most 1,048,576. Iterators
//! cache one 128-ID tile for either encoding; exact-model seeks use arithmetic.
//!
//! Segment choice uses an anchored slope-envelope heuristic over a fixed set
//! of error budgets, not globally optimal minimax fitting or page partitioning.
//! A locally cheaper model can leave worse page padding than delta-only coding.
//! The byte layout is experimental and deliberately has no compatibility promise.
//! L0LEARN3/LPG3 identify the SIMD layout; old prototype frames must be rebuilt.
//! Bitpacking uses runtime SIMD dispatch. The disk reader lives in storage::compressed.
mod model;
mod packing;

use crate::{
    core::DocId,
    index::{
        block::{AdvanceDoc, AdvanceResult, PostingBlock, PostingBlockIter},
        source::{PostingIter, PostingIterSkipSpans, PostingSource, PostingSourceSkipSpans},
    },
};
use std::io;

pub const PAGE_BYTES: usize = 4096;
pub const MAX_ID: u32 = u32::MAX;
pub const SHORT_LIST: usize = 32;
const HEADER: usize = 16;
const DESCRIPTOR: usize = 28;
const FRACTION_BITS: u32 = 16;
pub(crate) const MAX_PAGE_DOCS: usize = 1 << 20;
const LIST_HEADER: usize = 32;

#[derive(Clone, Copy, Debug)]
pub enum Codec {
    Learned,
    Delta,
}
#[derive(Debug, Default)]
pub struct Statistics {
    pub bytes: usize,
    pub pages: usize,
    pub model_segments: usize,
    pub delta_segments: usize,
    pub zero_bit_documents: usize,
    pub residual_bytes: usize,
    pub metadata_bytes: usize,
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn u32_at(b: &[u8], n: usize) -> u32 {
    u32::from_le_bytes(b[n..n + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], n: usize) -> u64 {
    u64::from_le_bytes(b[n..n + 8].try_into().unwrap())
}
fn four(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}

#[derive(Clone)]
struct Segment {
    first: usize,
    count: usize,
    payload: usize,
    width: u8,
    delta: bool,
    intercept: i64,
    slope: u64,
    max: DocId,
}
impl Segment {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&(self.count as u32).to_le_bytes());
        out.extend_from_slice(&(self.payload as u16).to_le_bytes());
        out.push(self.width);
        out.push(u8::from(self.delta));
        out.extend_from_slice(&self.intercept.to_le_bytes());
        out.extend_from_slice(&self.slope.to_le_bytes());
        out.extend_from_slice(&self.max.get().to_le_bytes());
    }
}
/// Immutable encoded page (or tightly packed short list). Iterators borrow bytes.
pub struct Block {
    pub(crate) data: Vec<u8>,
    segments: Vec<Segment>,
    pub(crate) docs: usize,
    pub(crate) max: DocId,
    tiny: bool,
}
impl Block {
    pub(crate) fn build(ids: &[DocId], codec: Codec) -> (Self, usize) {
        let mut segments = Vec::new();
        let mut payloads = Vec::new();
        let (mut docs, mut used) = (0, HEADER);
        while docs < ids.len().min(MAX_PAGE_DOCS) && PAGE_BYTES - used >= DESCRIPTOR {
            let tail = &ids[docs..ids.len().min(MAX_PAGE_DOCS)];
            let candidate = match codec {
                Codec::Learned => model::choose(tail, PAGE_BYTES - used),
                Codec::Delta => model::delta(tail, PAGE_BYTES - used),
            };
            let payload = packing::pack(candidate.values(tail), candidate.count, candidate.width);
            used += DESCRIPTOR + payload.len();
            segments.push(Segment {
                first: docs,
                count: candidate.count,
                payload: 0,
                width: candidate.width,
                delta: candidate.delta,
                intercept: candidate.intercept,
                slope: candidate.slope,
                max: ids[docs + candidate.count - 1],
            });
            docs += candidate.count;
            payloads.push(payload);
        }
        let mut data = Vec::with_capacity(PAGE_BYTES);
        data.extend_from_slice(b"LPG3");
        data.extend_from_slice(&(docs as u32).to_le_bytes());
        data.extend_from_slice(&(segments.len() as u16).to_le_bytes());
        data.extend_from_slice(&(used as u16).to_le_bytes());
        data.extend_from_slice(&[0; 4]);
        let mut offset = HEADER + DESCRIPTOR * segments.len();
        for (segment, payload) in segments.iter_mut().zip(&payloads) {
            segment.payload = offset;
            segment.encode(&mut data);
            offset += payload.len();
        }
        for payload in payloads {
            data.extend_from_slice(&payload);
        }
        debug_assert_eq!(data.len(), used);
        data.resize(PAGE_BYTES, 0);
        (
            Self {
                data,
                segments,
                docs,
                max: ids[docs - 1],
                tiny: false,
            },
            docs,
        )
    }
    /// Decode trusted disk bytes without validating page contents. File metadata
    /// is checked when opening the index; query reads trust the immutable payload.
    pub(crate) fn decode(data: &[u8]) -> Self {
        let docs = u32_at(data, 4) as usize;
        let count = u16::from_le_bytes(data[8..10].try_into().unwrap()) as usize;
        let mut first = 0;
        let segments: Vec<_> = data[HEADER..HEADER + count * DESCRIPTOR]
            .chunks_exact(DESCRIPTOR)
            .map(|entry| {
                let count = u32_at(entry, 0) as usize;
                let segment = Segment {
                    first,
                    count,
                    payload: u16::from_le_bytes(entry[4..6].try_into().unwrap()) as usize,
                    width: entry[6],
                    delta: entry[7] == 1,
                    intercept: i64::from_le_bytes(entry[8..16].try_into().unwrap()),
                    slope: u64_at(entry, 16),
                    max: DocId::new(u32_at(entry, 24)).unwrap(),
                };
                first += count;
                segment
            })
            .collect();
        Self {
            data: data.to_vec(),
            max: segments.last().unwrap().max,
            segments,
            docs,
            tiny: false,
        }
    }
    pub(crate) fn decode_short(data: Vec<u8>, docs: usize) -> Self {
        let max = DocId::new(four(&data[(docs - 1) * 4..])).unwrap();
        Self {
            data,
            docs,
            max,
            segments: Vec::new(),
            tiny: true,
        }
    }
    pub(crate) fn parse(data: &[u8]) -> io::Result<Self> {
        if data.len() != PAGE_BYTES || &data[..4] != b"LPG3" || data[12..16] != [0; 4] {
            return Err(invalid("invalid learned page header"));
        }
        let docs = u32_at(data, 4) as usize;
        let count = u16::from_le_bytes(data[8..10].try_into().unwrap()) as usize;
        let used = u16::from_le_bytes(data[10..12].try_into().unwrap()) as usize;
        let mut offset = HEADER + count * DESCRIPTOR;
        if docs == 0
            || docs > MAX_PAGE_DOCS
            || count == 0
            || offset > used
            || used > PAGE_BYTES
            || data[used..].iter().any(|&v| v != 0)
        {
            return Err(invalid("invalid page sizes"));
        }
        let mut segments = Vec::with_capacity(count);
        let mut first = 0;
        for entry in data[HEADER..offset].chunks_exact(DESCRIPTOR) {
            let n = u32_at(entry, 0) as usize;
            let payload = u16::from_le_bytes(entry[4..6].try_into().unwrap()) as usize;
            let width = entry[6];
            let delta = entry[7] == 1;
            let intercept = i64::from_le_bytes(entry[8..16].try_into().unwrap());
            let slope = u64_at(entry, 16);
            let max = DocId::new(u32_at(entry, 24)).ok_or_else(|| invalid("zero maximum"))?;
            if n == 0
                || n > docs - first
                || width > 32
                || entry[7] > 1
                || (delta && (n > 128 || slope != 0))
                || slope.checked_mul(n as u64 - 1).is_none()
                || payload != offset
            {
                return Err(invalid("invalid segment"));
            }
            offset += packing::bytes(n, width);
            if offset > used {
                return Err(invalid("truncated residual payload"));
            }
            segments.push(Segment {
                first,
                count: n,
                payload,
                width,
                delta,
                intercept,
                slope,
                max,
            });
            first += n;
        }
        if first != docs || offset != used {
            return Err(invalid("inconsistent page counts"));
        }
        let max = segments.last().unwrap().max;
        let block = Self {
            data: data.to_vec(),
            segments,
            docs,
            max,
            tiny: false,
        };
        // Validate once, without allocating decoded documents. Query iterators
        // are infallible resident blocks and can then use unchecked arithmetic.
        let mut previous = 0u64;
        for s in &block.segments {
            if s.width == 0 {
                // An exact model/run can be validated from its endpoints,
                // without visiting potentially a million implied documents.
                let first = s.intercept as i128;
                let last = first
                    + if s.delta {
                        s.count as i128 - 1
                    } else {
                        ((s.slope * (s.count as u64 - 1)) >> FRACTION_BITS) as i128
                    };
                if first <= previous as i128
                    || last > MAX_ID as i128
                    || last != s.max.get() as i128
                    || (!s.delta && s.count > 1 && s.slope < (1 << FRACTION_BITS))
                {
                    return Err(invalid("invalid exact segment"));
                }
                previous = last as u64;
                continue;
            }
            let mut running = s.intercept as i128;
            let mut residuals = [0; packing::TILE];
            for i in 0..s.count {
                if i % packing::TILE == 0 {
                    packing::unpack(
                        &block.data[s.payload..],
                        i / packing::TILE,
                        s.width,
                        &mut residuals,
                    );
                }
                let residual = residuals[i % packing::TILE];
                let value = if s.delta {
                    if i == 0 && residual != 0 {
                        return Err(invalid("invalid initial delta"));
                    }
                    if i != 0 {
                        running += residual as i128 + 1;
                    }
                    running
                } else {
                    s.intercept as i128
                        + ((s.slope * i as u64) >> FRACTION_BITS) as i128
                        + residual as i128
                };
                if value <= previous as i128 || value > MAX_ID as i128 {
                    return Err(invalid("invalid or unordered document ID"));
                }
                previous = value as u64;
            }
            if previous != s.max.get() as u64 {
                return Err(invalid("incorrect segment maximum"));
            }
        }
        Ok(block)
    }
}
/// Resident source backed by encoded bytes. It plugs into existing operators;
/// production file loading and publication are implemented by separate modules.
pub struct EncodedList {
    blocks: Vec<Block>,
    pub(crate) docs: usize,
}
impl EncodedList {
    pub fn encode(ids: &[DocId], codec: Codec) -> io::Result<Self> {
        if ids.windows(2).any(|w| w[0] >= w[1]) {
            return Err(invalid("expected increasing nonzero 32-bit IDs"));
        }
        let mut blocks = Vec::new();
        if ids.len() <= SHORT_LIST {
            if let Some(&max) = ids.last() {
                let mut data = Vec::with_capacity(ids.len() * 4);
                for id in ids {
                    data.extend_from_slice(&id.get().to_le_bytes()[..4]);
                }
                blocks.push(Block {
                    data,
                    segments: Vec::new(),
                    docs: ids.len(),
                    max,
                    tiny: true,
                });
            }
        } else {
            let mut pos = 0;
            while pos < ids.len() {
                let (block, n) = Block::build(&ids[pos..], codec);
                blocks.push(block);
                pos += n;
            }
        }
        Ok(Self {
            blocks,
            docs: ids.len(),
        })
    }
    pub fn statistics(&self) -> Statistics {
        let mut stats = Statistics {
            bytes: LIST_HEADER,
            metadata_bytes: LIST_HEADER,
            ..Default::default()
        };
        for b in &self.blocks {
            stats.bytes += b.data.len();
            if b.tiny {
                continue;
            }
            stats.pages += 1;
            stats.metadata_bytes += HEADER + DESCRIPTOR * b.segments.len();
            for s in &b.segments {
                if s.delta {
                    stats.delta_segments += 1;
                } else {
                    stats.model_segments += 1;
                }
                if s.width == 0 {
                    stats.zero_bit_documents += s.count;
                }
                stats.residual_bytes += packing::bytes(s.count, s.width);
            }
        }
        stats
    }
    /// Self-contained experimental framing. Concatenating short-list frames
    /// never reserves or aligns a separate 4 KiB page for each list.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut data = Vec::with_capacity(self.statistics().bytes);
        data.extend_from_slice(b"L0LEARN3");
        data.extend_from_slice(&(self.docs as u64).to_le_bytes());
        data.extend_from_slice(&(self.blocks.len() as u32).to_le_bytes());
        data.extend_from_slice(&u32::from(self.docs > SHORT_LIST).to_le_bytes());
        data.extend_from_slice(&(self.statistics().bytes as u64).to_le_bytes());
        for b in &self.blocks {
            data.extend_from_slice(&b.data);
        }
        data
    }
    pub fn from_bytes(data: &[u8]) -> io::Result<Self> {
        if data.len() < LIST_HEADER
            || &data[..8] != b"L0LEARN3"
            || u64_at(data, 24) != data.len() as u64
        {
            return Err(invalid("invalid list frame"));
        }
        let docs = usize::try_from(u64_at(data, 8)).map_err(|_| invalid("list too large"))?;
        let count = u32_at(data, 16) as usize;
        let kind = u32_at(data, 20);
        let mut blocks = Vec::new();
        if kind == 0 {
            if docs > SHORT_LIST
                || count != usize::from(docs != 0)
                || data.len() != LIST_HEADER + 4 * docs
            {
                return Err(invalid("invalid short list"));
            }
            let mut previous = 0;
            for bytes in data[LIST_HEADER..].chunks_exact(4) {
                let id = four(bytes);
                if id <= previous {
                    return Err(invalid("unordered short list"));
                }
                previous = id;
            }
            if docs != 0 {
                blocks.push(Block {
                    data: data[LIST_HEADER..].to_vec(),
                    segments: Vec::new(),
                    docs,
                    max: DocId::new(previous).unwrap(),
                    tiny: true,
                });
            }
        } else {
            if kind != 1
                || docs <= SHORT_LIST
                || count == 0
                || (data.len() - LIST_HEADER) % PAGE_BYTES != 0
                || count != (data.len() - LIST_HEADER) / PAGE_BYTES
            {
                return Err(invalid("invalid page directory"));
            }
            let mut total = 0usize;
            let mut previous = 0;
            for bytes in data[LIST_HEADER..].chunks_exact(PAGE_BYTES) {
                let block = Block::parse(bytes)?;
                if block.first().get() <= previous {
                    return Err(invalid("unordered pages"));
                }
                previous = block.max.get();
                total = total
                    .checked_add(block.docs)
                    .ok_or_else(|| invalid("count overflow"))?;
                blocks.push(block);
            }
            if total != docs {
                return Err(invalid("incorrect list count"));
            }
        }
        Ok(Self { blocks, docs })
    }
}

pub struct BlockIter<B: std::ops::Deref<Target = Block>> {
    block: B,
    position: usize,
    segment: usize,
    cached: Option<(usize, usize)>,
    decoded: [u32; packing::TILE],
}
impl<B: std::ops::Deref<Target = Block>> BlockIter<B> {
    pub(crate) fn new(block: B) -> Self {
        Self {
            block,
            position: 0,
            segment: 0,
            cached: None,
            decoded: [0; packing::TILE],
        }
    }

    fn at(&mut self, position: usize) -> DocId {
        if self.block.tiny {
            return DocId::new(four(&self.block.data[position * 4..])).unwrap();
        }
        let s = &self.block.segments[self.segment];
        let local = position - s.first;
        if !s.delta && s.width == 0 {
            return DocId::new(
                (s.intercept + ((s.slope * local as u64) >> FRACTION_BITS) as i64) as u32,
            )
            .unwrap();
        }
        self.fill_cache(position);
        DocId::new(self.decoded[local % packing::TILE]).unwrap()
    }
    fn fill_cache(&mut self, position: usize) {
        let s = &self.block.segments[self.segment];
        let local = position - s.first;
        let tile = local / packing::TILE;
        if self.cached != Some((self.segment, tile)) {
            let payload = &self.block.data[s.payload..];
            if s.delta {
                packing::delta(payload, s.width, s.intercept as u32, &mut self.decoded);
            } else {
                packing::unpack(payload, tile, s.width, &mut self.decoded);
                let n = (s.count - tile * packing::TILE).min(packing::TILE);
                for (i, residual) in self.decoded[..n].iter_mut().enumerate() {
                    let ordinal = tile * packing::TILE + i;
                    *residual = (s.intercept
                        + ((s.slope * ordinal as u64) >> FRACTION_BITS) as i64
                        + *residual as i64) as u32;
                }
            }
            self.cached = Some((self.segment, tile));
        }
    }
    fn locate(&mut self) {
        if !self.block.tiny && self.position < self.block.docs {
            while self.position
                >= self.block.segments[self.segment].first + self.block.segments[self.segment].count
            {
                self.segment += 1;
            }
        }
    }
}
impl PostingBlock for Block {
    type D = DocId;
    type Iterator<'a> = BlockIter<&'a Block>;
    fn iter(&self) -> Self::Iterator<'_> {
        BlockIter {
            block: self,
            position: 0,
            segment: 0,
            cached: None,
            decoded: [0; packing::TILE],
        }
    }
    fn len(&self) -> u64 {
        self.docs as u64
    }
    fn last(&self) -> DocId {
        self.max
    }
}
impl<B: std::ops::Deref<Target = Block>> PostingBlockIter for BlockIter<B> {
    type D = DocId;
    fn document_offset(&self) -> u64 {
        self.position as u64
    }
    fn peek(&mut self) -> Option<DocId> {
        if self.position == self.block.docs {
            None
        } else {
            self.locate();
            Some(self.at(self.position))
        }
    }
    fn next(&mut self) -> Option<DocId> {
        let value = self.peek()?;
        self.position += 1;
        Some(value)
    }
    fn next_n(&mut self, out: &mut [Option<DocId>]) -> usize {
        let mut written = 0;
        while written < out.len() && self.position < self.block.docs {
            if self.block.tiny {
                out[written] = self.next();
                written += 1;
                continue;
            }
            self.locate();
            self.fill_cache(self.position);
            let s = &self.block.segments[self.segment];
            let local = self.position - s.first;
            let start = local % packing::TILE;
            let n = (packing::TILE - start)
                .min(s.count - local)
                .min(out.len() - written);
            for (slot, &id) in out[written..written + n]
                .iter_mut()
                .zip(&self.decoded[start..start + n])
            {
                *slot = DocId::new(id);
            }
            self.position += n;
            written += n;
        }
        written
    }
    fn skip(&mut self, n: u64) {
        self.position += n.min((self.block.docs - self.position) as u64) as usize;
    }
    fn advance_batch_in_block(
        &mut self,
        targets: &[DocId],
        out: &mut [Option<AdvanceDoc<DocId>>],
    ) -> usize {
        for (written, (&target, slot)) in targets.iter().zip(out.iter_mut()).enumerate() {
            if self.position == self.block.docs {
                return written;
            }
            // Reuse the decoded tile across targets, without model arithmetic,
            // segment searches, or per-comparison cache lookups. Galloping makes
            // nearby (and repeated/backward) targets cheap while preserving the
            // forward-only scalar contract.
            if !self.block.tiny {
                self.locate();
                let s = &self.block.segments[self.segment];
                let local = self.position - s.first;
                let tile = local / packing::TILE;
                let end = s.count.min((tile + 1) * packing::TILE);
                if self.cached == Some((self.segment, tile))
                    && target.get() <= self.decoded[(end - 1) % packing::TILE]
                {
                    let start = local % packing::TILE;
                    let tail = &self.decoded[start..end - tile * packing::TILE];
                    let mut hi = 1;
                    while hi < tail.len() && tail[hi - 1] < target.get() {
                        hi = (hi * 2).min(tail.len());
                    }
                    let skipped = tail[..hi].partition_point(|&id| id < target.get());
                    self.position += skipped;
                    let id = DocId::new(tail[skipped]).unwrap();
                    *slot = Some(if id == target {
                        AdvanceDoc::Found(id)
                    } else {
                        AdvanceDoc::NotFound(id)
                    });
                    continue;
                }
            }
            let result = self.advance(target).result;
            if matches!(result, AdvanceDoc::End) {
                return written;
            }
            *slot = Some(result);
        }
        targets.len().min(out.len())
    }
    fn advance(&mut self, target: DocId) -> AdvanceResult<DocId> {
        let before = self.position;
        if self.position < self.block.docs && !self.block.tiny {
            self.locate();
            if self.block.segments[self.segment].max < target {
                self.segment +=
                    self.block.segments[self.segment..].partition_point(|s| s.max < target);
            }
            if self.segment == self.block.segments.len() {
                self.position = self.block.docs;
            } else {
                self.position = self.position.max(self.block.segments[self.segment].first);
            }
        }
        if self.position < self.block.docs {
            let (mut lo, mut hi) = (
                self.position,
                if self.block.tiny {
                    self.block.docs
                } else {
                    let s = &self.block.segments[self.segment];
                    s.first + s.count
                },
            );
            if !self.block.tiny {
                let s = &self.block.segments[self.segment];
                if !s.delta && s.slope != 0 {
                    // IDs = intercept + floor(slope*i / 2^16) + residual,
                    // where 0 <= residual <= 2^width-1. Bound the search before
                    // decoding any tile; exact models need no decode on seeks.
                    let ordinal = |threshold: i128| -> usize {
                        if threshold <= 0 {
                            0
                        } else {
                            (((threshold as u128) << FRACTION_BITS).div_ceil(s.slope as u128))
                                .min(s.count as u128) as usize
                        }
                    };
                    let relative = target.get() as i128 - s.intercept as i128;
                    lo = lo.max(s.first + ordinal(relative - ((1i128 << s.width) - 1)));
                    hi = hi
                        .min(s.first + ordinal(relative).saturating_add(1))
                        .max(lo);
                }
            }
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self.at(mid) < target {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            self.position = lo;
        }
        let result = match self.peek() {
            Some(id) if id == target => AdvanceDoc::Found(id),
            Some(id) => AdvanceDoc::NotFound(id),
            None => AdvanceDoc::End,
        };
        AdvanceResult {
            skipped: (self.position - before) as u64,
            result,
        }
    }
}
pub struct ListIter<'a> {
    list: &'a EncodedList,
    next: usize,
}
impl PostingSource for EncodedList {
    type D = DocId;
    type Iterator<'a> = ListIter<'a>;
    fn posting_iter(&self) -> ListIter<'_> {
        ListIter {
            list: self,
            next: 0,
        }
    }
    fn num_docs(&self) -> u64 {
        self.docs as u64
    }
    fn num_blocks(&self) -> u64 {
        self.blocks.len() as u64
    }
}
impl<'a> PostingIter<'a> for ListIter<'a> {
    type Block = &'a Block;
    fn block_position(&self) -> u64 {
        self.next as u64
    }
    async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
        let b = self.list.blocks.get(self.next);
        self.next += usize::from(b.is_some());
        Ok(b)
    }
    async fn advance(&mut self, target: DocId) -> io::Result<Option<Self::Block>> {
        self.next += self.list.blocks[self.next..].partition_point(|b| b.max < target);
        self.next_block().await
    }
}
impl<'a> PostingSourceSkipSpans<'a> for EncodedList {
    fn num_skip_spans(&self) -> u64 {
        self.blocks.len() as u64
    }
}
impl<'a> PostingIterSkipSpans<'a> for ListIter<'a> {
    fn span_position(&self) -> u64 {
        self.next as u64
    }
    fn skip_spans(&mut self, n: u64) {
        self.next += n.min((self.list.blocks.len() - self.next) as u64) as usize;
    }
    async fn advance_in_span(&mut self, _target: DocId) -> io::Result<Option<Self::Block>> {
        self.next_block().await
    }
}
