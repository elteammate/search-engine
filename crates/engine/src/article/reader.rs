use super::{Coordinates, format::*, invalid};
use std::{
    fs::File,
    io::{self, BufReader, Read},
    os::unix::fs::FileExt,
};

pub(super) struct Part {
    pub meta: Segment,
    pub file: File,
    pub lexicon: fst::Map<Vec<u8>>,
}

// A per-request position over the shared segment. A File clone would still
// share the OS file offset. Keep the large payload in just its final Vec.
struct At<'a>(&'a File, u64);

impl Read for At<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read_at(buf, self.1)?;
        self.1 += n as u64;
        Ok(n)
    }
}

/// One immutable, combined list. The run boundary table on frequent terms
/// permits skipping to a row without decoding the intervening coordinates.
#[derive(Default)]
pub(super) struct PostingList {
    pub df: u32,
    ends: Vec<[u32; 3]>,
    payload: Vec<u8>,
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

impl PostingList {
    pub fn payload_bytes(&self) -> usize {
        self.payload.len()
    }

    fn header(&mut self, header: &[u8], rows: u32) -> io::Result<usize> {
        let size = word(header, 0) as usize;
        self.df = word(header, 4);
        let count = word(header, 8) as usize;

        if self.df == 0
            || self.df > rows
            || count > 2048
            || count > self.df as usize
            || !(2 * self.df as usize + 12 * count..=45 * self.df as usize + 12 * count)
                .contains(&size)
        {
            return Err(invalid("invalid posting header"));
        }
        self.ends.resize(count, [0; 3]);
        self.payload.resize(size - 12 * count, 0);
        Ok(size)
    }

    fn load(&mut self, src: &mut impl Read, rows: u32) -> io::Result<()> {
        let mut prior = [0; 3];
        for end in &mut self.ends {
            *end = [u32_in(src)?, u32_in(src)?, u32_in(src)?];
            if end[0] > rows
                || end[1] > self.df
                || end[2] as usize > self.payload.len()
                || (0..3).any(|i| end[i] <= prior[i])
            {
                return Err(invalid("invalid posting skip table"));
            }
            prior = *end;
        }

        if !self.ends.is_empty() && (prior[1] != self.df || prior[2] as usize != self.payload.len())
        {
            return Err(invalid("incomplete posting skip table"));
        }
        src.read_exact(&mut self.payload)
    }

    pub fn read(&mut self, input: &mut impl Read, rows: u32) -> io::Result<u64> {
        let mut header = [0; 12];
        input.read_exact(&mut header)?;
        let size = self.header(&header, rows)?;
        self.load(input, rows)?;
        Ok(size as u64 + 12)
    }

    pub fn at(part: &Part, offset: u64, rows: u32) -> io::Result<Self> {
        // Read small lists in a single I/O. A positional read leaves the
        // other searchers' file cursors alone.
        let mut first = [0; 4096];
        let n = part.file.read_at(&mut first, offset)?;

        if n < 12 {
            return Err(invalid("short posting header"));
        }

        let mut list = Self::default();
        let size = list.header(&first, rows)?;

        if offset < 8 || size as u64 + 12 > part.meta.data_bytes.saturating_sub(offset) {
            return Err(invalid("posting outside segment"));
        }

        if size + 12 <= n {
            list.load(&mut &first[12..12 + size], rows)?;
        } else {
            // Some skip tables extend beyond the initial buffer. Read
            // those small integers through a buffer and stream the body.
            let tail = BufReader::new(At(&part.file, offset + n as u64));
            list.load(&mut first[12..n].chain(tail), rows)?;
        }

        Ok(list)
    }

    pub fn cursor(&self) -> Cursor<'_> {
        Cursor {
            list: self,
            row: 0,
            count: 0,
            data: &self.payload,
            hit: Coordinates::default(),
        }
    }
}

pub(super) struct Cursor<'a> {
    list: &'a PostingList,
    pub row: u32,
    count: u32,
    data: &'a [u8],
    pub hit: Coordinates,
}

impl Cursor<'_> {
    pub fn byte_offset(&self) -> usize {
        self.list.payload.len() - self.data.len()
    }

    pub fn count_before(&mut self, row: u32) -> io::Result<u32> {
        Ok(if self.seek(row)? {
            self.count - 1
        } else {
            self.count
        })
    }

    #[inline(always)]
    pub fn next(&mut self) -> io::Result<bool> {
        if self.count == self.list.df {
            if !self.data.is_empty() {
                return Err(invalid("trailing posting data"));
            }

            return Ok(false);
        }

        let delta = crate::varint::take(&mut self.data)?;
        if delta == 0 {
            return Err(invalid("zero row delta"));
        }
        self.row = self
            .row
            .checked_add(delta)
            .ok_or_else(|| invalid("row overflow"))?;
        self.hit = Coordinates::decode(&mut self.data)?;
        self.count += 1;
        Ok(true)
    }

    pub fn seek(&mut self, target: u32) -> io::Result<bool> {
        if self.row >= target {
            return Ok(true);
        }

        let ends = &self.list.ends;
        let i = ends.partition_point(|e| e[0] < target);

        if i > 0 && ends[i - 1][1] > self.count {
            let [row, count, end] = ends[i - 1];
            self.row = row;
            self.count = count;
            self.data = &self.list.payload[end as usize..];
        }

        while self.row < target {
            if !self.next()? {
                return Ok(false);
            }
        }

        Ok(true)
    }

    /// Check the seek accelerator against the actual decoded stream.
    pub fn check_skip(&self) -> io::Result<()> {
        let ends = &self.list.ends;
        if let Ok(i) = ends.binary_search_by_key(&self.count, |e| e[1])
            && (ends[i][0] != self.row
                || ends[i][2] as usize + self.data.len() != self.list.payload.len())
        {
            return Err(invalid("skip entry does not match stream"));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Seek};

    #[test]
    fn positional_lookup_across_a_split_skip_table_and_large_payload() -> io::Result<()> {
        // 12 + 341*12 > 4096. A skip triple straddles the initial
        // buffer. The payload is larger than the reader buffer.
        const RUNS: u32 = 491;
        const DF: u32 = 20 * RUNS;
        let mut bytes = POST.to_vec();

        for n in [3 * DF + 12 * RUNS, DF, RUNS] {
            bytes.extend(n.to_le_bytes());
        }

        for r in 1..=RUNS {
            for n in [20 * r, 20 * r, 60 * r] {
                bytes.extend(n.to_le_bytes());
            }
        }

        for _ in 0..DF {
            bytes.extend([1, 2, 7]); // delta 1, body tf 1, position 7
        }

        let path = std::env::temp_dir().join(format!("article-tail-{}", std::process::id()));
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        fs::remove_file(path)?;
        file.write_all_at(&bytes, 0)?;
        let mut part = Part {
            meta: Segment {
                number: 0,
                first: "x".into(),
                last: "x".into(),
                terms: 1,
                postings: u64::from(DF),
                data_bytes: bytes.len() as u64,
                fst_bytes: 0,
            },
            file,
            lexicon: fst::Map::from_iter([("x", 8)]).unwrap(),
        };

        let data = PostingList::at(&part, 8, DF)?;
        let mut cur = data.cursor();
        assert!(cur.seek(DF)?);
        assert_eq!(cur.row, DF);
        assert_eq!(cur.hit.body.positions(), [7]);
        cur.check_skip()?;
        assert!(!cur.next()?);
        assert_eq!(part.file.stream_position()?, 0);
        part.file.set_len(bytes.len() as u64 - 1)?;
        assert!(PostingList::at(&part, 8, DF).is_err());
        Ok(())
    }
}
