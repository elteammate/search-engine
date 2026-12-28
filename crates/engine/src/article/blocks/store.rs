//! This file is local to one immutable snapshot. A copy or replacement
//! of a backing segment invalidates it even if the file length is unchanged.
use super::{Block, BlockInfo, Directory, List, MetaBlock, WIDTH};
use crate::article::{
    ArticleIndex, Wiki,
    format::{MIB, u32_in},
    invalid,
    reader::{Part, PostingList},
};
use fst::Streamer;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::Path,
    sync::Arc,
};

const MAGIC: &[u8; 8] = b"ARTBLK01";
const MAX_TERMS: usize = 256;
const BYTES: usize = 24;
const MAX_HEADER: usize = 4 * MIB as usize;

#[derive(Serialize, Deserialize, PartialEq)]
struct Source {
    version: u32,
    documents: u32,
    analyzer: String,
    // Stat the actual open file descriptors. ctime covers changes in place.
    segments: Vec<(u64, u64, u64, i64, i64)>,
}

impl Source {
    fn inspect(index: &ArticleIndex) -> io::Result<Self> {
        let mut segments = Vec::with_capacity(index.parts.len());
        for part in &index.parts {
            let m = part.file.metadata()?;
            segments.push((m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec()));
        }

        Ok(Self {
            version: index.info.version,
            documents: index.info.documents,
            analyzer: index.info.analyzer.clone(),
            segments,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    source: Source,
    entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Entry {
    word: String,
    part: usize,
    offset: u64,
    df: u32,
    start: u64,
    length: u32,
}

impl Entry {
    fn inspect(index: &ArticleIndex, part: usize, word: &[u8], offset: u64) -> io::Result<Self> {
        let p = index
            .parts
            .get(part)
            .ok_or_else(|| invalid("bad block segment"))?;
        let mut header = [0; 12];
        p.file.read_exact_at(&mut header, offset)?;
        let mut bytes = &header[..];
        let size = u32_in(&mut bytes)?;
        let df = u32_in(&mut bytes)?;
        let runs = u32_in(&mut bytes)?;

        if df == 0
            || df > index.info.documents
            || runs > df.min(2048)
            || size < 12 * runs
            || offset < 8
            || 12 + u64::from(size) > p.meta.data_bytes.saturating_sub(offset)
        {
            return Err(invalid("bad directory source header"));
        }

        Ok(Self {
            word: std::str::from_utf8(word)
                .map_err(io::Error::other)?
                .to_owned(),
            part,
            offset,
            df,
            start: offset + 12 + u64::from(12 * runs),
            length: size - 12 * runs,
        })
    }
}

impl Header {
    fn info(&self, file_bytes: u64) -> io::Result<BlockInfo> {
        let lanes = u64::from(self.source.documents).div_ceil(WIDTH as u64);
        let table_bytes = self.entries.len() as u64 * lanes * BYTES as u64;
        let filter_memory_bytes = lanes * size_of::<MetaBlock>() as u64;

        if self.entries.len() > MAX_TERMS || table_bytes + filter_memory_bytes > 1024 * MIB {
            return Err(invalid("block metadata exceeds budget"));
        }

        Ok(BlockInfo {
            terms: self.entries.len(),
            smallest_df: self.entries.iter().map(|e| e.df).min().unwrap_or(0),
            postings: self.entries.iter().map(|e| u64::from(e.df)).sum(),
            original_payload_bytes: self.entries.iter().map(|e| u64::from(e.length)).sum(),
            block_rows: WIDTH,
            table_bytes,
            filter_memory_bytes,
            file_bytes,
        })
    }

    // Do not read every list or do one disk seek per dictionary entry.
    // Neighboring FST offsets give a lower-cost test: a genuine posting
    // needs at least one row delta and one coordinate code.
    fn frequent(index: &ArticleIndex) -> io::Result<Self> {
        let source = Source::inspect(index)?;
        let cutoff = (3 * u64::from(source.documents)).div_ceil(100);
        let mut entries = Vec::new();

        for (part, p) in index.parts.iter().enumerate() {
            let mut stream = p.lexicon.stream();
            let mut last = Vec::new();
            let mut offset = 0;
            let mut visit = |end: u64, prior: u64, word: &[u8]| -> io::Result<()> {
                if end <= prior {
                    return Err(invalid("non-increasing dictionary offsets"));
                }

                if prior != 0 && end - prior >= 12 + 2 * cutoff {
                    let e = Entry::inspect(index, part, word, prior)?;
                    if e.start + u64::from(e.length) != end {
                        return Err(invalid("posting size differs from dictionary span"));
                    }

                    if u64::from(e.df) >= cutoff {
                        entries.push(e);
                    }
                }

                Ok(())
            };

            while let Some((word, next)) = stream.next() {
                visit(next, offset, &last)?;
                last.clear();
                last.extend_from_slice(word);
                offset = next;
            }
            visit(p.meta.data_bytes, offset, &last)?;
        }
        entries.sort_unstable_by(|a, b| b.df.cmp(&a.df).then(a.word.cmp(&b.word)));
        entries.truncate(MAX_TERMS);
        entries.sort_unstable_by(|a, b| a.word.cmp(&b.word));
        Ok(Self { source, entries })
    }
}

impl Block {
    fn write(self, dest: &mut impl Write) -> io::Result<()> {
        dest.write_all(&self.present.to_le_bytes())?;
        dest.write_all(&self.titles.to_le_bytes())?;
        dest.write_all(&self.end.to_le_bytes())?;

        for n in self.max_tf {
            dest.write_all(&n.to_le_bytes())?;
        }

        Ok(())
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let mut b = [0; BYTES];
        input.read_exact(&mut b)?;
        Ok(Self {
            present: u64::from_le_bytes(b[0..8].try_into().unwrap()),
            titles: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            end: u32::from_le_bytes(b[16..20].try_into().unwrap()),
            max_tf: [
                u16::from_le_bytes(b[20..22].try_into().unwrap()),
                u16::from_le_bytes(b[22..24].try_into().unwrap()),
            ],
        })
    }
}

fn write_list(out: &mut impl Write, e: &Entry, p: &Part, rows: u32) -> io::Result<()> {
    let list = PostingList::at(p, e.offset, rows)?;
    if list.df != e.df || list.payload_bytes() != e.length as usize {
        return Err(invalid("source changed during block build"));
    }

    let mut cursor = list.cursor();
    let mut block = Block::default();
    let mut lane = 0;

    while cursor.next()? {
        if cursor.row > rows {
            return Err(invalid("bad row in block source"));
        }

        let pos = cursor.row as usize - 1;
        while lane < pos / WIDTH {
            block.write(out)?;
            block = Block {
                end: block.end,
                ..Block::default()
            };
            lane += 1;
        }
        block.present |= 1 << (pos % WIDTH);
        let tf = [cursor.hit.title.tf, cursor.hit.body.tf];

        if tf[0] != 0 {
            block.titles |= 1 << (pos % WIDTH);
        }

        for (m, n) in block.max_tf.iter_mut().zip(tf) {
            *m = (*m).max(n.try_into().unwrap_or(u16::MAX));
        }
        block.end = cursor.byte_offset() as u32;
    }

    while lane < (rows as usize).div_ceil(WIDTH) {
        block.write(out)?;
        block = Block {
            end: block.end,
            ..Block::default()
        };
        lane += 1;
    }

    Ok(())
}

fn read_list(index: &ArticleIndex, input: &mut impl Read, e: &Entry) -> io::Result<List> {
    if Entry::inspect(index, e.part, e.word.as_bytes(), e.offset)? != *e
        || index.parts[e.part].lexicon.get(&e.word) != Some(e.offset)
    {
        return Err(invalid("block directory entry differs from snapshot"));
    }

    let rows = index.pages.len();
    let mut blocks = Vec::with_capacity(rows.div_ceil(WIDTH));
    let (mut df, mut english, mut end) = (0, 0, 0);

    for base in (0..rows).step_by(WIDTH) {
        let block = Block::read(input)?;
        let hits = block.present.count_ones();
        let size = block
            .end
            .checked_sub(end)
            .ok_or_else(|| invalid("bad block end"))?;
        if block
            .present
            .checked_shr((rows - base).min(WIDTH) as u32)
            .unwrap_or(0)
            != 0
            || block.titles & !block.present != 0
            || (block.titles == 0) != (block.max_tf[0] == 0)
            || (block.present != block.titles && block.max_tf[1] == 0)
            || !(2 * hits..=45 * hits).contains(&size)
        {
            return Err(invalid("invalid block mask or span"));
        }
        df += hits;

        // Compute against the live page directory. Do not trust a saved
        // language split or assume both editions are contiguous.
        if index.english_first {
            let n = (index.info.enwiki as usize).saturating_sub(base).min(WIDTH);
            english += (block.present & u64::MAX.checked_shr((WIDTH - n) as u32).unwrap_or(0))
                .count_ones();
        } else {
            let mut bits = block.present;
            while bits != 0 {
                english +=
                    u32::from(index.pages[base + bits.trailing_zeros() as usize].wiki == Wiki::En);
                bits &= bits - 1;
            }
        }
        end = block.end;
        blocks.push(block);
    }

    if df != e.df || end != e.length {
        return Err(invalid("incomplete block directory"));
    }

    Ok(List {
        df,
        english,
        nonempty: blocks.iter().filter(|b| b.present != 0).count() as u32,
        part: e.part,
        start: e.start,
        blocks,
    })
}

impl ArticleIndex {
    /// Create a new local, checksummed directory. No writes to the snapshot.
    /// Readers reject an interrupted file. Retry with a fresh destination.
    pub fn build_blocks(&self, path: &Path) -> io::Result<BlockInfo> {
        let path = crate::publication::destination(path)?;
        let h = Header::frequent(self)?;
        h.info(0)?;
        let json = serde_json::to_vec(&h)?;

        if json.len() > MAX_HEADER {
            return Err(invalid("too many block entries"));
        }

        let f = File::create_new(path)?;
        let mut encoder = zstd::Encoder::new(f, 1)?;
        encoder.include_checksum(true)?;
        let mut out = BufWriter::with_capacity(MIB as usize, encoder);
        out.write_all(MAGIC)?;
        out.write_all(&(json.len() as u32).to_le_bytes())?;
        out.write_all(&json)?;

        for e in &h.entries {
            write_list(&mut out, e, &self.parts[e.part], self.info.documents)?;
        }

        if Source::inspect(self)? != h.source {
            return Err(invalid("source changed during block build"));
        }

        let f = out.into_inner().map_err(|e| e.into_error())?.finish()?;
        f.sync_all()?;
        h.info(f.metadata()?.len())
    }

    /// Install only after validating the whole directory including the zstd
    /// frame checksum. An error leaves the exhaustive search path available.
    pub fn enable_blocks(&mut self, path: &Path) -> io::Result<BlockInfo> {
        self.blocks = None;
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut decoder = zstd::Decoder::new(file)?;
        decoder.window_log_max(24)?;
        let mut input = BufReader::with_capacity(MIB as usize, decoder);
        let mut magic = [0; 8];
        input.read_exact(&mut magic)?;
        let size_header = u32_in(&mut input)? as usize;

        if &magic != MAGIC || size_header > MAX_HEADER {
            return Err(invalid("unsupported block directory"));
        }

        let mut data = vec![0; size_header];
        input.read_exact(&mut data)?;
        let h: Header = serde_json::from_slice(&data)?;

        if h.source != Source::inspect(self)? {
            return Err(invalid("block source differs from open snapshot"));
        }

        let info = h.info(size)?;
        let mut terms = std::collections::HashMap::new();

        for e in &h.entries {
            let list = read_list(self, &mut input, e)?;
            if terms
                .insert(e.word.as_str().into(), Arc::new(list))
                .is_some()
            {
                return Err(invalid("duplicate block term"));
            }
        }

        if input.read(&mut [0])? != 0 {
            return Err(invalid("trailing block data"));
        }

        let filters = self.pages.chunks(WIDTH).map(MetaBlock::new).collect();
        self.blocks = Some(Directory { terms, filters });
        Ok(info)
    }
}
