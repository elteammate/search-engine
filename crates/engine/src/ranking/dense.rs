//! A corpus-trained latent semantic projection and exact cosine search.
//! Nothing here reads or writes a Boolean index.
use super::RankIndex;
use crate::{Term, tokenizer};
use serde::Serialize;
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufReader, Read, Write},
    path::Path,
};

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

impl RankIndex {
    // A deterministic mismatch check for accidental cross-wiring. The experiment
    // manifest separately records the SHA-256 digest of each input and model.
    fn identity(&self) -> u64 {
        let mut v = 0xcbf29ce484222325u64;
        let mut mix = |data: &[u8]| {
            for b in (data.len() as u64).to_le_bytes().iter().chain(data) {
                v = (v ^ u64::from(*b)).wrapping_mul(0x100000001b3);
            }
        };
        mix(tokenizer::ANALYZER_ID.as_bytes());

        for row in &self.docs {
            mix(&row.doc.id.to_le_bytes());
            mix(row.doc.title.as_bytes());
            mix(row.doc.text.as_bytes());
        }
        v
    }

    /// Stream a sparse matrix to an offline fitter. Row ordinals are zero based
    /// in ascending document ID order, identical to the rank snapshot.
    pub fn write_term_matrix(&self, mut out: impl Write) -> io::Result<()> {
        writeln!(
            out,
            "{}",
            serde_json::json!({"rows":self.docs.len(),"identity":self.identity()})
        )?;
        for (term, list) in &self.terms {
            let rows: Vec<_> = list
                .rows
                .iter()
                .map(|p| [p.row, p.tf[0], p.tf[1]])
                .collect();
            serde_json::to_writer(&mut out, &(term, rows))?;
            out.write_all(b"\n")?;
        }
        out.flush()
    }
}

// Transpose only within a small tile at open time. The exact scan can then
// accumulate independent scores together, preserving dimension order per dot.
const LANES: usize = 8;

pub struct DenseIndex {
    dims: usize,
    ids: Vec<u32>,
    terms: HashMap<Term, (f32, Vec<f32>)>,
    docs: Vec<[f32; LANES]>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct DenseHit {
    pub id: u32,
    pub cosine: f32,
}

fn bytes<const N: usize>(reader: &mut impl Read) -> io::Result<[u8; N]> {
    let mut data = [0; N];
    reader.read_exact(&mut data)?;
    Ok(data)
}

fn floats(reader: &mut impl Read, dims: usize) -> io::Result<Vec<f32>> {
    let mut data = Vec::with_capacity(dims);
    for _ in 0..dims {
        let v = f32::from_le_bytes(bytes(reader)?);
        if !v.is_finite() || v.abs() > 1.001 {
            return Err(invalid("invalid projection value"));
        }
        data.push(v);
    }

    Ok(data)
}

impl DenseIndex {
    /// Read a SERDENS1 projection bound to this corpus. Each row is either
    /// unit normalized or all zero when the passage has no retained words.
    pub fn open(index: &RankIndex, path: impl AsRef<Path>) -> io::Result<Self> {
        let mut input = BufReader::new(File::open(path)?);
        if &bytes::<8>(&mut input)? != b"SERDENS1"
            || u64::from_le_bytes(bytes(&mut input)?) != index.identity()
        {
            return Err(invalid("dense model and snapshot do not match"));
        }

        let dims = u32::from_le_bytes(bytes(&mut input)?) as usize;
        let rows = u32::from_le_bytes(bytes(&mut input)?) as usize;
        let columns = u32::from_le_bytes(bytes(&mut input)?) as usize;

        if !(1..=512).contains(&dims)
            || rows != index.docs.len()
            || columns == 0
            || columns > index.terms.len()
            || (rows + columns) * dims > 64 << 20
        {
            return Err(invalid("invalid dense dimensions"));
        }

        let mut terms = HashMap::new();
        for _ in 0..columns {
            let len = u32::from_le_bytes(bytes(&mut input)?) as usize;
            if len > 1 << 20 {
                return Err(invalid("oversized dense term"));
            }

            let mut word = vec![0; len];
            input.read_exact(&mut word)?;
            let key = Term::new(std::str::from_utf8(&word).map_err(|_| invalid("invalid term"))?);
            let idf = f32::from_le_bytes(bytes(&mut input)?);
            let vector = floats(&mut input, dims)?;

            if !(1.0..=32.).contains(&idf)
                || !index.terms.contains_key(&key)
                || terms.insert(key, (idf, vector)).is_some()
            {
                return Err(invalid("invalid dense vocabulary"));
            }
        }

        let mut ids = Vec::with_capacity(rows);
        let mut docs = Vec::with_capacity(rows.div_ceil(LANES) * dims);

        for doc in index.documents() {
            let row = floats(&mut input, dims)?;
            let norm = row.iter().map(|v| v * v).sum::<f32>();

            if row.iter().all(|&x| x == 0.) {
                continue;
            }

            if (norm - 1.).abs() > 0.001 {
                return Err(invalid("unnormalized dense row"));
            }

            let lane = ids.len() % LANES;
            if lane == 0 {
                docs.resize(docs.len() + dims, [0.; LANES]);
            }

            let start = docs.len() - dims;
            for (tile, value) in docs[start..].iter_mut().zip(row) {
                tile[lane] = value;
            }
            ids.push(doc.id);
        }

        if input.read(&mut [0])? != 0 {
            return Err(invalid("trailing dense data"));
        }

        Ok(Self {
            dims,
            ids,
            terms,
            docs,
        })
    }

    pub fn dimensions(&self) -> usize {
        self.dims
    }

    fn encode(&self, text: &str) -> Result<Option<Vec<f32>>, &'static str> {
        if text.len() > 4096 {
            return Err("query exceeds 4096 bytes");
        }

        // Sorted accumulation makes scores reproducible even near ties.
        let mut counts = std::collections::BTreeMap::<Term, u32>::new();
        for (i, word) in tokenizer::tokenize(text).enumerate() {
            if i >= super::MAX_WORDS {
                return Err("query exceeds 64 tokens");
            }
            *counts.entry(word).or_default() += 1;
        }

        let mut query = vec![0.; self.dims];
        for (word, n) in counts {
            if let Some((idf, vector)) = self.terms.get(&word) {
                let weight = (1. + (n as f32).ln()) * idf;
                for (q, v) in query.iter_mut().zip(vector) {
                    *q += weight * v;
                }
            }
        }

        let norm = query.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm == 0. {
            return Ok(None);
        }

        for v in &mut query {
            *v /= norm;
        }

        Ok(Some(query))
    }

    pub fn search(&self, text: &str, limit: usize) -> Result<Vec<DenseHit>, &'static str> {
        if !(1..=1000).contains(&limit) {
            return Err("dense limit must be 1..1000");
        }

        let Some(query) = self.encode(text)? else {
            return Ok(Vec::new());
        };

        let mut hits = Vec::with_capacity(self.ids.len());

        for (ids, block) in self
            .ids
            .chunks(LANES)
            .zip(self.docs.chunks_exact(self.dims))
        {
            let mut dot = [-0.0; LANES];
            for (&weight, tile) in query.iter().zip(block) {
                for (score, &value) in dot.iter_mut().zip(tile) {
                    *score += value * weight;
                }
            }

            for (&id, cosine) in ids.iter().zip(dot) {
                hits.push(DenseHit { id, cosine });
            }
        }
        super::keep_best(&mut hits, limit, |a, b| {
            b.cosine.total_cmp(&a.cosine).then_with(|| a.id.cmp(&b.id))
        });
        Ok(hits)
    }
}
