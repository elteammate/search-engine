//! K-way merge in term order. Rebase only the first ID of each sorted run
//! fragment. Postings for a term are contiguous across languages. The checkpoint
//! stores the byte offset of each first *unconsumed* key, including read-ahead.
use super::{build::Space, format::*, invalid};
use crate::Term;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
    time::Instant,
};

const SEGMENT_BYTES: u64 = 384 * MIB;
const SEGMENT_TERMS: u32 = 1_000_000;
const SKIP_AT: u32 = 4096;

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    segment: Segment,
    cursors: Vec<u64>,
}

struct Input<'a> {
    reader: BufReader<File>,
    run: &'a Run,
    offset: u64,
}

impl Input<'_> {
    fn next_key(&mut self, buf: &mut Vec<u8>) -> io::Result<Option<Term>> {
        if self.offset == self.run.run_bytes {
            return Ok(None);
        }

        let len = u32_in(&mut self.reader)? as usize;
        if len == 0 || len > MAX_TEXT {
            return Err(invalid("bad run key length"));
        }
        buf.resize(len, 0);
        self.reader.read_exact(buf)?;
        Ok(Some(Term::new(
            std::str::from_utf8(buf).map_err(io::Error::other)?,
        )))
    }

    fn append(&mut self, key: &Term, fragment: &mut Vec<u8>, dst: &mut List) -> io::Result<()> {
        let count = u32_in(&mut self.reader)?;
        let last = u32_in(&mut self.reader)?;
        let n = u32_in(&mut self.reader)?;

        if count == 0
            || count > self.run.count
            || last < self.run.first_row
            || last - self.run.first_row >= self.run.count
            || n < 2
            || u64::from(n) > 45 * u64::from(count)
        {
            return Err(invalid("bad run fragment"));
        }
        fragment.resize(n as usize, 0);
        self.reader.read_exact(fragment)?;
        self.offset += 16 + key.len() as u64 + u64::from(n);
        let mut data = &fragment[..];
        let first = crate::varint::take(&mut data)?;

        if first < self.run.first_row
            || first > last
            || first <= dst.last
            || last - first + 1 < count
        {
            return Err(invalid("overlapping run IDs"));
        }
        crate::varint::put(&mut dst.bytes, first - dst.last);
        dst.bytes.extend_from_slice(data);
        dst.df += count;
        dst.last = last;
        let end = u32::try_from(dst.bytes.len()).map_err(io::Error::other)?;
        dst.skips.push([last, dst.df, end]);
        Ok(())
    }
}

#[derive(Default)]
struct List {
    bytes: Vec<u8>,
    df: u32,
    last: u32,
    skips: Vec<[u32; 3]>,
}

impl List {
    fn flush(&mut self, out: &mut impl Write) -> io::Result<u64> {
        if self.df < SKIP_AT {
            self.skips.clear();
        }

        let size =
            u32::try_from(self.bytes.len() + 12 * self.skips.len()).map_err(io::Error::other)?;
        for n in [size, self.df, self.skips.len() as u32] {
            out.write_all(&n.to_le_bytes())?;
        }

        for block in self.skips.drain(..) {
            for n in block {
                out.write_all(&n.to_le_bytes())?;
            }
        }
        out.write_all(&self.bytes)?;
        self.bytes.clear();
        self.df = 0;
        self.last = 0;
        Ok(u64::from(size) + 12)
    }
}

type Keys = BinaryHeap<Reverse<(Term, usize)>>;

fn segment(
    root: &Path,
    number: u32,
    keys: &mut Keys,
    inputs: &mut [Input<'_>],
) -> io::Result<Segment> {
    let mut fst = fst::MapBuilder::new(writer(&name(root, "segments", number, "fst"))?)
        .map_err(io::Error::other)?;
    let mut post = writer(&name(root, "segments", number, "bin"))?;
    post.write_all(POST)?;
    let mut bytes = 8;
    let mut terms = 0;
    let mut postings = 0u64;
    let mut first = String::new();
    let mut last = Term::default();
    let mut scratch = Vec::new();
    let mut list = List::default();

    while bytes < SEGMENT_BYTES && terms < SEGMENT_TERMS {
        let Some(Reverse((term, mut index))) = keys.pop() else {
            break;
        };

        if terms == 0 {
            first = term.to_string();
        }
        fst.insert(&term, bytes).map_err(io::Error::other)?;
        loop {
            let current = &mut inputs[index];
            current.append(&term, &mut scratch, &mut list)?;

            if let Some(next) = current.next_key(&mut scratch)? {
                if next <= term {
                    return Err(invalid("unsorted run"));
                }
                keys.push(Reverse((next, index)));
            }

            if !matches!(keys.peek(),Some(Reverse((t,_))) if t==&term) {
                break;
            }

            let Reverse((_, i)) = keys.pop().unwrap();
            index = i;
        }
        postings += u64::from(list.df);
        bytes += list.flush(&mut post)?;
        terms += 1;
        last = term;
    }

    let data_bytes = finish(post)?;
    if data_bytes != bytes {
        return Err(invalid("incorrect posting extent"));
    }

    let fst_bytes = finish(fst.into_inner().map_err(io::Error::other)?)?;
    Ok(Segment {
        number,
        first,
        last: last.into(),
        terms,
        postings,
        data_bytes,
        fst_bytes,
    })
}

pub(super) fn merge(
    root: &Path,
    runs: &[Run],
    space: &Space,
    limit: Option<usize>,
) -> io::Result<(Vec<Segment>, bool)> {
    let mut segments = Vec::new();
    let mut cursors = vec![8; runs.len()];

    loop {
        let number = segments.len() as u32;
        let path = name(root, "segments", number, "json");

        if !path.try_exists()? {
            break;
        }

        let saved: Checkpoint = read_json(&path)?;
        if saved.segment.number != number
            || saved.cursors.len() != runs.len()
            || saved
                .cursors
                .iter()
                .zip(&cursors)
                .zip(runs)
                .any(|((&c, &prev), r)| c < prev || c > r.run_bytes)
        {
            return Err(invalid("incompatible merge checkpoint"));
        }
        sized(
            &name(root, "segments", number, "fst"),
            saved.segment.fst_bytes,
        )?;
        sized(
            &name(root, "segments", number, "bin"),
            saved.segment.data_bytes,
        )?;
        cursors = saved.cursors;
        segments.push(saved.segment);
    }
    eprintln!(
        "merge inputs={} resumed_segments={}",
        runs.len(),
        segments.len()
    );
    let mut inputs = Vec::new();
    let mut keys = Keys::new();
    let mut buf = Vec::new();
    let buffer_bytes = (1024 * MIB as usize / runs.len()).min(4 * MIB as usize);

    for (i, (run, offset)) in runs.iter().zip(cursors).enumerate() {
        let mut file = sized(&name(root, "runs", run.number, "bin"), run.run_bytes)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut input = Input {
            reader: BufReader::with_capacity(buffer_bytes, file),
            run,
            offset,
        };

        if let Some(t) = input.next_key(&mut buf)? {
            keys.push(Reverse((t, i)));
        }
        inputs.push(input);
    }

    let previous = segments.len();
    while !keys.is_empty() {
        if segments.len() - previous >= limit.unwrap_or(usize::MAX) {
            return Ok((segments, false));
        }
        space.require(1536 * MIB)?;
        let start = Instant::now();
        let number = segments.len() as u32;
        let s = segment(root, number, &mut keys, &mut inputs)?;
        space.account(s.data_bytes + s.fst_bytes + 65536);
        eprintln!(
            "segment={} terms={} postings={} bytes={} dictionary={} elapsed={:.3}s",
            s.number,
            s.terms,
            s.postings,
            s.data_bytes,
            s.fst_bytes,
            start.elapsed().as_secs_f64()
        );
        let saved = Checkpoint {
            segment: s,
            cursors: inputs.iter().map(|i| i.offset).collect(),
        };
        publish(&name(root, "segments", number, "json"), &saved)?;
        segments.push(saved.segment);
    }

    Ok((segments, true))
}
