//! Standalone, small-corpus rank snapshots. The Boolean index is never an input.
//! A checksummed zstd frame contains the analyzer, original documents with
//! field lengths, and a sorted term directory interleaved with posting streams.
//! A stream repeats (row gap, title tf, body tf, title gaps, body gaps).
//! Each integer is unsigned LEB128. Rows and field positions start at one.
use crate::{Document, Term, tokenizer};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
};

const MAGIC: &[u8; 8] = b"SERANK01";
const MAX_DOCS: usize = 100_000;
const MAX_INPUT: usize = 128 << 20;
const MAX_RECORD: usize = 16 << 20;
const MAX_PAYLOAD: usize = 512 << 20;

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn put(out: &mut Vec<u8>, mut n: u32) {
    while n >= 128 {
        out.push((n as u8) | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn get(bytes: &mut &[u8]) -> io::Result<u32> {
    let mut n = 0;
    for shift in (0..=28).step_by(7) {
        let (&byte, tail) = bytes.split_first().ok_or_else(|| invalid("short varint"))?;
        if shift == 28 && byte > 15 {
            return Err(invalid("varint exceeds u32"));
        }
        *bytes = tail;
        n |= u32::from(byte & 127) << shift;
        if byte < 128 {
            return Ok(n);
        }
    }
    Err(invalid("unterminated varint"))
}

fn next(bytes: &mut &[u8], last: u32, end: u32) -> io::Result<u32> {
    last.checked_add(get(bytes)?)
        .filter(|&n| n > last && n <= end)
        .ok_or_else(|| invalid("invalid posting gap"))
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Posting {
    pub row: u32,
    pub tf: [u32; 2],
    offset: u32,
}

#[derive(Default)]
pub(super) struct List {
    pub rows: Vec<Posting>,
    pub df: [u32; 2],
    bytes: Vec<u8>,
}

impl List {
    fn record(&mut self, row: u32, tf: [u32; 2], offset: usize) {
        for (df, count) in self.df.iter_mut().zip(tf) {
            *df += u32::from(count > 0);
        }
        self.rows.push(Posting {
            row,
            tf,
            offset: offset as u32,
        });
    }

    fn push(&mut self, row: u32, positions: [Vec<u32>; 2]) {
        put(
            &mut self.bytes,
            row + 1 - self.rows.last().map_or(0, |p| p.row + 1),
        );
        let tf = positions.each_ref().map(|v| v.len() as u32);
        for count in tf {
            put(&mut self.bytes, count);
        }
        self.record(row, tf, self.bytes.len());
        for field in positions {
            let mut last = 0;
            for pos in field {
                put(&mut self.bytes, pos - last);
                last = pos;
            }
        }
    }

    // Validate the compressed stream once, retaining offsets for late position access.
    fn decode(bytes: Vec<u8>, docs: &[Row], totals: &mut [[u32; 2]]) -> io::Result<Self> {
        let mut list = Self::default();
        let mut input = bytes.as_slice();
        let mut id = 0;
        while !input.is_empty() {
            id = next(&mut input, id, docs.len() as u32)?;
            let row = (id - 1) as usize;
            let counts = [get(&mut input)?, get(&mut input)?];
            if counts == [0, 0] {
                return Err(invalid("empty posting"));
            }
            list.record(id - 1, counts, bytes.len() - input.len());
            for (field, count) in counts.into_iter().enumerate() {
                let len = docs[row].lengths[field];
                totals[row][field] = totals[row][field]
                    .checked_add(count)
                    .filter(|&n| n <= len)
                    .ok_or_else(|| invalid("invalid field frequency"))?;
                let mut pos = 0;
                for _ in 0..count {
                    pos = next(&mut input, pos, len)?;
                }
            }
        }
        list.bytes = bytes;
        Ok(list)
    }

    pub fn positions(&self, p: Posting) -> [Vec<u32>; 2] {
        let mut input = &self.bytes[p.offset as usize..];
        p.tf.map(|count| {
            let mut pos = 0;
            (0..count)
                .map(|_| {
                    pos += get(&mut input).expect("validated posting");
                    pos
                })
                .collect()
        })
    }
}

pub(super) struct Row {
    pub doc: Document,
    pub lengths: [u32; 2],
}

/// One language/collection. Documents and term headers are resident. The
/// position payload stays compressed until a scorer needs a matching row.
pub struct RankIndex {
    pub(super) docs: Vec<Row>,
    pub(super) terms: BTreeMap<Term, List>,
    pub(super) averages: [f64; 2],
}

#[derive(Debug, Serialize)]
pub struct IndexStats {
    pub documents: usize,
    pub terms: usize,
    pub postings: usize,
    pub positions: u64,
    pub average_lengths: [f64; 2],
    pub encoded_posting_bytes: u64,
    pub reference_u32_bytes: u64,
}

fn block(writer: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
    writer.write_all(bytes)
}

fn number(reader: &mut impl Read) -> io::Result<u32> {
    let mut buf = [0; 4];
    reader.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_block(reader: &mut impl Read, max: usize) -> io::Result<Vec<u8>> {
    let n = number(reader)? as usize;
    if n > max {
        return Err(invalid("oversized rank block"));
    }
    let mut bytes = Vec::new();
    reader.take(n as u64).read_to_end(&mut bytes)?;
    if bytes.len() != n {
        return Err(invalid("truncated rank block"));
    }
    Ok(bytes)
}

impl RankIndex {
    /// Build a bounded rank snapshot from plain JSONL, independently of the Boolean files.
    pub fn from_jsonl(source: impl AsRef<Path>) -> io::Result<Self> {
        let file = File::open(source)?;
        if !file.metadata()?.is_file() || file.metadata()?.len() > MAX_INPUT as u64 {
            return Err(invalid("expected a JSONL file up to 128 MiB"));
        }
        let mut docs = Vec::new();
        for (i, line) in BufReader::new(file).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if line.len() > MAX_RECORD || docs.len() >= MAX_DOCS {
                return Err(invalid("rank fixture exceeds document limits"));
            }
            docs.push(
                serde_json::from_str(&line)
                    .map_err(|e| invalid(&format!("line {}: {e}", i + 1)))?,
            );
        }
        Self::build(docs)
    }

    pub fn build(mut input: Vec<Document>) -> io::Result<Self> {
        if input.is_empty() || input.len() > MAX_DOCS {
            return Err(invalid("expected 1 to 100000 documents"));
        }
        input.sort_unstable_by_key(|d| d.id);
        if input[0].id == 0 || input.windows(2).any(|w| w[0].id == w[1].id) {
            return Err(invalid("rank document IDs must be nonzero and unique"));
        }
        let mut docs = Vec::with_capacity(input.len());
        let mut terms = BTreeMap::<Term, List>::new();
        let mut size = 0;
        for doc in input {
            let len = serde_json::to_vec(&doc)?.len();
            size += len;
            if len > MAX_RECORD || size > MAX_INPUT {
                return Err(invalid("rank input exceeds scratch limits"));
            }
            let mut seen = HashMap::<Term, [Vec<u32>; 2]>::new();
            let mut lengths = [0u32; 2];
            for (field, text) in [&doc.title, &doc.text].into_iter().enumerate() {
                for word in tokenizer::tokenize(text) {
                    lengths[field] += 1;
                    seen.entry(word).or_default()[field].push(lengths[field]);
                }
            }
            for (term, positions) in seen {
                terms
                    .entry(term)
                    .or_default()
                    .push(docs.len() as u32, positions);
            }
            docs.push(Row { doc, lengths });
        }
        Self::finish(docs, terms)
    }

    fn finish(docs: Vec<Row>, terms: BTreeMap<Term, List>) -> io::Result<Self> {
        let averages = [0, 1].map(|field| {
            docs.iter()
                .map(|d| f64::from(d.lengths[field]))
                .sum::<f64>()
                / docs.len() as f64
        });
        let size: usize = terms
            .iter()
            .map(|(term, list)| term.len() + list.bytes.len() + 8)
            .sum();
        if size > MAX_PAYLOAD - MAX_INPUT - 16 * MAX_DOCS - 1024 {
            return Err(invalid("rank snapshot exceeds payload budget"));
        }
        Ok(Self {
            docs,
            terms,
            averages,
        })
    }

    pub fn stats(&self) -> IndexStats {
        let postings = self.terms.values().map(|list| list.rows.len()).sum();
        let positions: u64 = self
            .docs
            .iter()
            .flat_map(|d| d.lengths)
            .map(u64::from)
            .sum();
        IndexStats {
            documents: self.docs.len(),
            terms: self.terms.len(),
            postings,
            positions,
            average_lengths: self.averages,
            encoded_posting_bytes: self.terms.values().map(|l| l.bytes.len() as u64).sum(),
            reference_u32_bytes: 4 * (3 * postings as u64 + positions),
        }
    }

    pub fn documents(&self) -> impl ExactSizeIterator<Item = &Document> {
        self.docs.iter().map(|r| &r.doc)
    }

    pub fn document(&self, id: u32) -> Option<&Document> {
        self.docs
            .binary_search_by_key(&id, |r| r.doc.id)
            .ok()
            .map(|i| &self.docs[i].doc)
    }

    /// A new file only. Partial frames cannot be opened as complete snapshots.
    pub fn write_new(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let mut out = File::create_new(path)?;
        out.write_all(MAGIC)?;
        let mut out = zstd::stream::Encoder::new(out, 3)?;
        out.include_checksum(true)?;
        block(&mut out, tokenizer::ANALYZER_ID.as_bytes())?;
        out.write_all(&(self.docs.len() as u32).to_le_bytes())?;
        for row in &self.docs {
            block(&mut out, &serde_json::to_vec(&row.doc)?)?;
            for len in row.lengths {
                out.write_all(&len.to_le_bytes())?;
            }
        }
        out.write_all(&(self.terms.len() as u32).to_le_bytes())?;
        for (word, list) in &self.terms {
            block(&mut out, word.as_bytes())?;
            block(&mut out, &list.bytes)?;
        }
        out.finish()?.sync_all()
    }

    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(invalid("expected SERANK01 snapshot"));
        }
        let mut decoder = zstd::stream::Decoder::new(file)?;
        decoder.window_log_max(27)?;
        let mut r = decoder.take(MAX_PAYLOAD as u64 + 1);
        if read_block(&mut r, 128)? != tokenizer::ANALYZER_ID.as_bytes() {
            return Err(invalid("incompatible rank analyzer"));
        }
        let n = number(&mut r)? as usize;
        if !(1..=MAX_DOCS).contains(&n) {
            return Err(invalid("invalid document count"));
        }
        let mut docs = Vec::with_capacity(n);
        let mut last = 0;
        let mut total = 0;
        for _ in 0..n {
            let raw = read_block(&mut r, MAX_RECORD)?;
            total += raw.len();
            let doc: Document = serde_json::from_slice(&raw)?;
            if doc.id <= last || total > MAX_INPUT {
                return Err(invalid("invalid rank document directory"));
            }
            last = doc.id;
            let lengths = [number(&mut r)?, number(&mut r)?];
            docs.push(Row { doc, lengths });
        }
        let mut totals = vec![[0; 2]; n];
        let mut terms = BTreeMap::new();
        for _ in 0..number(&mut r)? {
            let term = String::from_utf8(read_block(&mut r, MAX_INPUT)?)
                .map_err(|_| invalid("invalid rank term"))?;
            let bytes = read_block(&mut r, MAX_PAYLOAD)?;
            if bytes.is_empty() || term.is_empty() || terms.contains_key(term.as_str()) {
                return Err(invalid("invalid rank dictionary"));
            }
            terms.insert(Term::new(term), List::decode(bytes, &docs, &mut totals)?);
        }
        if r.read(&mut [0])? != 0
            || r.limit() == 0
            || totals.iter().zip(&docs).any(|(t, d)| *t != d.lengths)
        {
            return Err(invalid("rank snapshot length mismatch"));
        }
        Self::finish(docs, terms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsigned_gaps_and_frequencies_are_checked() {
        let mut data = vec![];
        for n in [0, 1, 127, 128, 16383, 16384, u32::MAX] {
            put(&mut data, n);
        }
        let mut bytes = &data[..];
        for n in [0, 1, 127, 128, 16383, 16384, u32::MAX] {
            assert_eq!(get(&mut bytes).unwrap(), n);
        }
        assert!(bytes.is_empty());
        assert!(get(&mut &[0x80][..]).is_err());
        assert!(get(&mut &[0xff; 5][..]).is_err());
        assert!(next(&mut &[0][..], 1, 4).is_err());
        assert!(next(&mut &[1][..], u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn gap_stream_reconstructs_each_uncompressed_position() {
        let docs: Vec<_> = (0..300)
            .map(|id| Row {
                doc: Document {
                    id: id + 1,
                    title: String::new(),
                    url: String::new(),
                    text: String::new(),
                    metadata: Default::default(),
                },
                lengths: [1000, 200000],
            })
            .collect();
        let reference = [
            (0, [vec![1, 127, 255], vec![]]),
            (129, [vec![], (1..=300).collect()]),
            (299, [vec![5], vec![3, 1024, 198000]]),
        ];
        let mut list = List::default();
        for (row, positions) in reference.clone() {
            list.push(row, positions);
        }
        let opened = List::decode(list.bytes, &docs, &mut vec![[0; 2]; docs.len()]).unwrap();
        assert_eq!(opened.df, [2, 2]);
        for (posting, (row, positions)) in opened.rows.iter().zip(reference) {
            assert_eq!(posting.row, row);
            assert_eq!(opened.positions(*posting), positions);
        }
        for malformed in [
            vec![1, 0, 0],
            vec![0, 1, 0, 1],
            vec![1, 1, 0, 0],
            vec![1, 0, 2, 1],
        ] {
            assert!(List::decode(malformed, &docs, &mut vec![[0; 2]; docs.len()]).is_err());
        }
    }
}
