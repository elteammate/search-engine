//! Resident codec comparison, not a disk-I/O benchmark.
//! cargo run --release -p engine --example learned_bench -- NEW_DIRECTORY [TOKENS_BIN]
use engine::{
    core::DocId,
    index::{
        block::AdvanceDoc,
        cursor::{Cursor, CursorExt},
        dyn_source::DynPostingSource,
        operators::{AndStrategy, BatchedAnd},
        storage::learned::{Codec, EncodedList},
    },
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    hint::black_box,
    io::{self, BufReader, Read, Write},
    path::Path,
    task::{Context, Poll, Waker},
    time::Instant,
};
fn d<T: TryInto<u32>>(v: T) -> DocId
where
    T::Error: std::fmt::Debug,
{
    DocId::new(v.try_into().unwrap()).unwrap()
}
fn drive<T>(f: impl Future<Output = io::Result<T>>) -> T {
    let mut f = std::pin::pin!(f);
    match f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(r) => r.unwrap(),
        Poll::Pending => panic!("resident source suspended"),
    }
}
fn scan(mut cursor: impl Cursor<D = DocId> + Unpin) -> (usize, u64) {
    let mut out = [None; 256];
    let (mut count, mut sum) = (0, 0u64);
    loop {
        let n = drive(cursor.next_n(&mut out));
        if n == 0 {
            break;
        }
        count += n;
        for v in &out[..n] {
            sum = sum.wrapping_add(v.unwrap().get() as u64);
        }
    }
    (count, sum)
}
fn median(mut f: impl FnMut()) -> f64 {
    f();
    let mut samples = Vec::new();
    for _ in 0..9 {
        let start = Instant::now();
        f();
        samples.push(start.elapsed().as_secs_f64() * 1e6);
    }
    samples.sort_by(f64::total_cmp);
    samples[4]
}
fn seeks(source: &dyn DynPostingSource<D = DocId>, targets: &[DocId]) -> Vec<Option<DocId>> {
    let mut cursor = source.cursor();
    targets
        .iter()
        .map(|&t| match drive(cursor.advance(t)) {
            AdvanceDoc::Found(v) | AdvanceDoc::NotFound(v) => Some(v),
            AdvanceDoc::End => None,
        })
        .collect()
}
fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}
fn postings(source: impl Read) -> io::Result<BTreeMap<String, Box<[DocId]>>> {
    let mut lists: BTreeMap<_, Vec<_>> = [
        "title:anarchism",
        "title:history",
        "content:the",
        "content:of",
        "content:science",
        "content:art",
        "content:anarchism",
        "content:computer",
        "content:history",
        "content:music",
    ]
    .into_iter()
    .map(|s| (s.to_string(), Vec::new()))
    .collect();
    let mut r = BufReader::with_capacity(1 << 20, source);
    let mut magic = [0; 8];
    r.read_exact(&mut magic)?;
    if &magic != b"L0TOK001" {
        return Err(io::Error::other("invalid token header"));
    }
    let mut term = Vec::new();
    let mut documents = 0;
    loop {
        let mut id = [0; 8];
        if r.read(&mut id[..1])? == 0 {
            break;
        }
        r.read_exact(&mut id[1..])?;
        let id = d(u64::from_be_bytes(id));
        for field in ["title:", "content:"] {
            term.clear();
            term.extend_from_slice(field.as_bytes());
            for _ in 0..read_u32(&mut r)? {
                let n = read_u32(&mut r)? as usize;
                if n > 1 << 24 {
                    return Err(io::Error::other("invalid token length"));
                }
                term.resize(field.len() + n, 0);
                r.read_exact(&mut term[field.len()..])?;
                let key = std::str::from_utf8(&term).map_err(io::Error::other)?;
                if let Some(ids) = lists.get_mut(key) {
                    ids.push(id);
                }
            }
        }
        documents += 1;
        if documents % 50000 == 0 {
            eprintln!("Read {documents} documents");
        }
    }
    Ok(lists
        .into_iter()
        .map(|(key, ids)| (key, ids.into_boxed_slice()))
        .collect())
}
fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let out = Path::new(args.get(1).expect("NEW_DIRECTORY [TOKENS_BIN]"));
    fs::create_dir(engine::publication::destination(out)?)?;
    // A cached subset keyed only by the output directory could belong to
    // another export. Always derive the ten lists from the requested input.
    let mut lists = match args.get(2) {
        Some(tokens) => postings(fs::File::open(tokens)?)?,
        None => BTreeMap::new(),
    };
    lists.insert("synthetic:dense".into(), (1..=200000).map(d).collect());
    lists.insert(
        "synthetic:stride".into(),
        (1..=200000).map(|i| d(i * 97)).collect(),
    );
    let mut seed = 42u64;
    let mut v = 1;
    lists.insert(
        "synthetic:irregular".into(),
        (0..200000)
            .map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                v += 1 + (seed >> 32) % 10000;
                d(v)
            })
            .collect(),
    );
    let mut rows = Vec::<Value>::new();
    let mut encoded = BTreeMap::new();
    for (name, ids) in &lists {
        let expected = scan(ids.cursor());
        let targets: Vec<_> = ids
            .iter()
            .step_by((ids.len() / 1000).max(1))
            .map(|v| d(v.get().saturating_sub(1).max(1)))
            .collect();
        let expected_seeks = seeks(ids, &targets);
        let raw_us = median(|| {
            black_box(scan(ids.cursor()));
        });
        rows.push(json!({"list":name,"codec":"raw32","documents":ids.len(),"bytes":ids.len()*4,"posting_page_bytes":ids.len().div_ceil(1024).max(1)*4096,"scan_us":raw_us,"seek_us":median(||{black_box(seeks(ids,&targets));}),"seek_count":targets.len()}));
        for (label, codec) in [("learned", Codec::Learned), ("delta", Codec::Delta)] {
            let start = Instant::now();
            let list = EncodedList::encode(ids, codec)?;
            let build_ms = start.elapsed().as_secs_f64() * 1000.;
            let stats = list.statistics();
            let path = out.join(format!("{}-{label}.bin", name.replace(':', "-")));
            fs::File::create_new(&path)?.write_all(&list.to_bytes())?;
            let loaded = EncodedList::from_bytes(&fs::read(path)?)?;
            assert_eq!(scan(loaded.cursor()), expected);
            assert_eq!(seeks(&loaded, &targets), expected_seeks);
            let scan_us = median(|| {
                black_box(scan(loaded.cursor()));
            });
            let seek_us = median(|| {
                black_box(seeks(&loaded, &targets));
            });
            println!(
                "{name:24} {label:7} {:7} docs {:8} bytes scan {scan_us:9.1} us seek {seek_us:9.1} us",
                ids.len(),
                stats.bytes
            );
            rows.push(json!({"list":name,"codec":label,"documents":ids.len(),"bytes":stats.bytes,"pages":stats.pages,"metadata_bytes":stats.metadata_bytes,"residual_bytes":stats.residual_bytes,"model_segments":stats.model_segments,"delta_segments":stats.delta_segments,"zero_bit_documents":stats.zero_bit_documents,"build_ms":build_ms,"scan_us":scan_us,"seek_us":seek_us,"seek_count":targets.len()}));
            encoded.insert((name.clone(), label), loaded);
        }
    }
    let mut intersections = Vec::new();
    for (a, b) in [
        ("content:science", "content:art"),
        ("content:anarchism", "content:the"),
        ("synthetic:stride", "synthetic:dense"),
    ] {
        let (Some(left), Some(right)) = (lists.get(a), lists.get(b)) else {
            continue;
        };
        let run = |l: &dyn DynPostingSource<D = DocId>, r: &dyn DynPostingSource<D = DocId>| {
            scan(BatchedAnd::with_strategy(
                l.cursor(),
                r.cursor(),
                AndStrategy::LeftFirst,
            ))
        };
        let expected = run(left, right);
        for label in ["raw32", "learned", "delta"] {
            let (l, r): (
                &dyn DynPostingSource<D = DocId>,
                &dyn DynPostingSource<D = DocId>,
            ) = if label == "raw32" {
                (left, right)
            } else {
                (
                    &encoded[&(a.to_string(), label)],
                    &encoded[&(b.to_string(), label)],
                )
            };
            assert_eq!(run(l, r), expected);
            let us = median(|| {
                black_box(run(l, r));
            });
            intersections
                .push(json!({"left":a,"right":b,"codec":label,"documents":expected.0,"us":us}));
        }
    }
    let report = json!({
        "method": "resident encoded sources; bitpacking 0.9.3 BitPacker4x runtime SIMD dispatch; cached 128-value tiles; median of nine warmed runs; scan batches 256; timings include cursor construction; seek timing includes result-vector allocation; frame bytes include metadata and page padding; raw32 bytes exclude metadata; no disk I/O in timed region",
        "lists": rows,
        "intersections": intersections,
    });
    fs::File::create_new(out.join("report.json"))?
        .write_all(&serde_json::to_vec_pretty(&report)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_terms_use_their_exact_exported_field() {
        let mut stream = b"L0TOK001".to_vec();
        for (id, fields) in [
            (7_u64, ["history", "notselected"]),
            (4_294_967_295, ["art", "history"]),
        ] {
            stream.extend(id.to_be_bytes());
            for field in fields {
                stream.extend(1_u32.to_be_bytes());
                stream.extend((field.len() as u32).to_be_bytes());
                stream.extend(field.as_bytes());
            }
        }
        let lists = postings(&stream[..]).unwrap();
        assert_eq!(&*lists["title:history"], &[d(7)]);
        assert_eq!(&*lists["content:history"], &[d(u32::MAX)]);
        assert!(lists["content:art"].is_empty());
        assert_eq!(lists.len(), 10);
        stream.pop();
        assert!(postings(&stream[..]).is_err());
    }
}
