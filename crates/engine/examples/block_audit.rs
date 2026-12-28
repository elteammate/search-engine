//! Offline cross-check of ARTBLK01 against immutable article v2 payloads.
//! Run check-blocks first for source binding. Intentionally independent of
//! the production cursor, coordinate decoder and directory builder.
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env,
    fs::{File, read},
    io::{BufReader, Read},
    os::unix::fs::FileExt,
    path::Path,
};

#[derive(Deserialize)]
struct Entry {
    word: String,
    part: usize,
    offset: u64,
    start: u64,
    df: u32,
    length: u32,
}

#[derive(Deserialize)]
struct Header {
    source: Value,
    entries: Vec<Entry>,
}

fn varint(bytes: &mut &[u8]) -> u32 {
    let mut v = 0;
    for shift in (0..=28).step_by(7) {
        let (&b, tail) = bytes.split_first().expect("block cuts through a posting");
        *bytes = tail;
        assert!(shift < 28 || b < 16, "varint overflow");
        v |= u32::from(b & 127) << shift;
        if b < 128 {
            return v;
        }
    }
    unreachable!()
}

#[derive(Debug, Default, PartialEq)]
struct Span {
    present: u64,
    titles: u64,
    maxima: [u16; 2],
}

// The directory supplies only a proposed byte cut. Recreate the absolute
// row from deltas across cuts and require every posting to belong here.
fn decode(
    mut bytes: &[u8],
    row: &mut u32,
    base: u32,
    documents: u32,
    totals: &mut [u64; 2],
) -> Span {
    let mut span = Span::default();
    while !bytes.is_empty() {
        let delta = varint(&mut bytes);
        assert_ne!(delta, 0);
        *row = row.checked_add(delta).unwrap();
        assert!(*row <= documents && *row > base && *row - base <= 64);
        let bit = 1 << (*row - base - 1);
        span.present |= bit;
        let code = varint(&mut bytes);
        assert_ne!(code, 0);
        let mut tf = [0, code / 2];
        if code & 1 != 0 {
            span.titles |= bit;
            tf[0] = varint(&mut bytes);
            assert_ne!(tf[0], 0);
        }
        for ((m, sum), freq) in span.maxima.iter_mut().zip(&mut *totals).zip(tf) {
            *sum += u64::from(freq);
            *m = (*m).max(freq.min(65535) as u16);
            for j in 0..freq.min(3) {
                let gap = varint(&mut bytes);
                assert!(j == 0 || gap > 0);
            }
        }
    }
    span
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().collect::<Vec<_>>();
    let frequencies = args.len() == 4 && args[3] == "--frequencies";
    if frequencies {
        args.pop();
    }
    let [_, root, path]: [_; 3] = args
        .try_into()
        .expect("usage: block_audit V2_SNAPSHOT ARTBLK01_FILE [--frequencies]");
    let root = Path::new(&root);
    let manifest: Value = serde_json::from_slice(&read(root.join("manifest.json"))?)?;
    let plan = &manifest["plan"];
    assert_eq!(plan["version"], 2);
    assert_eq!(plan["position_cap"], 3);
    let docs = u32::try_from(plan["documents"].as_u64().unwrap())?;
    let mut decoder = zstd::Decoder::new(File::open(path)?)?;
    decoder.window_log_max(24)?;
    let mut input = BufReader::with_capacity(1 << 20, decoder);
    let mut prefix = [0; 12];
    input.read_exact(&mut prefix)?;
    assert_eq!(&prefix[..8], b"ARTBLK01");
    let n = u32::from_le_bytes(prefix[8..].try_into()?) as usize;
    assert!(n <= 4 << 20);
    let mut header = vec![0; n];
    input.read_exact(&mut header)?;
    let h: Header = serde_json::from_slice(&header)?;
    assert_eq!(h.source["documents"], docs);
    assert!(!h.entries.is_empty() && h.entries.len() <= 256);
    let mut part = None;
    let mut payload = Vec::new();
    let mut terms = Vec::new();
    let (mut postings, mut bytes, mut nonempty, mut saturated) = (0u64, 0u64, 0u64, 0u64);
    for e in &h.entries {
        if part.as_ref().map(|(i, _, _)| *i) != Some(e.part) {
            let stem = root.join("segments").join(format!("{:05}", e.part));
            let map = fst::Map::new(read(stem.with_extension("fst"))?)?;
            part = Some((e.part, map, File::open(stem.with_extension("bin"))?));
        }
        let (_, map, file) = part.as_ref().unwrap();
        assert_eq!(map.get(&e.word), Some(e.offset));
        let mut list = [0; 12];
        file.read_exact_at(&mut list, e.offset)?;
        let size = u32::from_le_bytes(list[..4].try_into()?);
        assert_eq!(e.df, u32::from_le_bytes(list[4..8].try_into()?));
        let skips = 12 * u64::from(u32::from_le_bytes(list[8..].try_into()?));
        assert_eq!(e.start, e.offset + 12 + skips);
        assert_eq!(u64::from(size), skips + u64::from(e.length));
        assert!(e.df <= docs && u64::from(e.length) <= 45 * u64::from(e.df));
        payload.resize(e.length as usize, 0);
        file.read_exact_at(&mut payload, e.start)?;
        let (mut row, mut from, mut hits) = (0, 0, 0);
        let mut totals = [0; 2];
        for base in (0..docs).step_by(64) {
            let mut b = [0; 24];
            input.read_exact(&mut b)?;
            let end = u32::from_le_bytes(b[16..20].try_into()?) as usize;
            let stored = Span {
                present: u64::from_le_bytes(b[..8].try_into()?),
                titles: u64::from_le_bytes(b[8..16].try_into()?),
                maxima: [
                    u16::from_le_bytes(b[20..22].try_into()?),
                    u16::from_le_bytes(b[22..].try_into()?),
                ],
            };
            let actual = decode(&payload[from..end], &mut row, base, docs, &mut totals);
            assert_eq!(stored, actual, "term {:?}, base {base}", e.word);
            hits += actual.present.count_ones();
            nonempty += u64::from(actual.present != 0);
            saturated += u64::from(actual.maxima.contains(&u16::MAX));
            from = end;
        }
        assert_eq!(hits, e.df);
        assert_eq!(from, payload.len());
        if frequencies {
            terms.push(
                json!({"word":e.word, "df":hits, "title":totals[0], "body":totals[1],
                              "bytes":e.length}),
            );
        }
        postings += u64::from(hits);
        bytes += u64::from(e.length);
    }
    assert_eq!(input.read(&mut [0])?, 0, "trailing directory data");
    let mut report = json!({"terms":h.entries.len(), "documents":docs, "postings":postings,
        "payload_bytes":bytes, "nonempty":nonempty, "saturated_blocks":saturated,
        "entries":h.entries.len() * docs.div_ceil(64) as usize});
    if frequencies {
        report["frequencies"] = Value::Array(terms);
    }
    println!("{report}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carries_row_over_empty_range_and_checks_both_fields() {
        let mut row = 0;
        let mut totals = [0; 2];
        // Row 64, one body position at zero. Row 129 has a title and body.
        assert_eq!(
            decode(&[64, 2, 0], &mut row, 0, 129, &mut totals).present,
            1 << 63
        );
        assert_eq!(decode(&[], &mut row, 64, 129, &mut totals), Span::default());
        assert_eq!(
            decode(&[65, 5, 1, 0, 130, 1, 5], &mut row, 128, 129, &mut totals),
            Span {
                present: 1,
                titles: 1,
                maxima: [1, 2]
            }
        );
        assert_eq!(totals, [1, 3]);
    }

    #[test]
    fn large_full_tf_uses_three_offsets_and_a_saturated_maximum() {
        let mut row = 0;
        // Body TF 65,536 followed by a separate single title hit.
        let data = [1, 128, 128, 8, 0, 1, 1, 1, 1, 1, 0];
        let mut totals = [0; 2];
        let found = decode(&data, &mut row, 0, 2, &mut totals);
        assert_eq!(totals, [1, 65536]);
        assert_eq!(found.maxima, [1, u16::MAX]);
        assert_eq!(found.present, 3);
        assert_eq!(found.titles, 2);
    }

    #[test]
    #[should_panic(expected = "block cuts through a posting")]
    fn rejects_partial_term_at_the_boundary() {
        decode(&[1, 4, 1], &mut 0, 0, 1, &mut [0; 2]);
    }
}
