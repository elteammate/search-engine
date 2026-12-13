//! Bounded complement experiment on an immutable, sparse live-document universe.
//! Run: cargo run --release -p engine --example and_not_bench -- /hdd/search-engine/benchmarks/NEW_RUN
//! No production corpus is read or modified. Output includes construction/storage
//! costs; warm query timings do not pretend to measure cold HDD latency.
use engine::{
    core::DocId,
    index::{builder::DiskIndexWriter, loader, storage::learned::Codec},
    query::{
        PostingProperties, QueryDraft,
        execute::execute,
        plan::{Catalog, plan},
    },
};
use std::{io, path::Path, time::Instant};

async fn count(plan: &engine::query::plan::Plan<'_>) -> io::Result<(usize, u64)> {
    let mut executor = execute(plan);
    let mut out = [None; 256];
    let (mut n, mut checksum) = (0, 0);
    loop {
        let got = executor.next_batch(&mut out).await?;
        if got == 0 {
            break;
        }
        n += got;
        checksum += out[..got]
            .iter()
            .map(|d| d.unwrap().get() as u64)
            .sum::<u64>();
    }
    Ok((n, checksum))
}
async fn run(root: &Path) -> io::Result<()> {
    std::fs::create_dir(root)?; // create-new: never overwrite a previous experiment
    let universe: Vec<_> = (1..=100_000u32)
        .filter(|i| i % 29 != 0)
        .map(|i| DocId::new(2 * i + 1).unwrap())
        .collect();
    let negative: Vec<_> = universe
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 100 != 0)
        .map(|(_, d)| *d)
        .collect();
    let missing: Vec<_> = universe
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 100 == 0)
        .map(|(_, d)| *d)
        .collect();
    let mut near = negative.clone();
    near.push(missing[missing.len() - 1]);
    near.sort_unstable();
    let rare: Vec<_> = universe.iter().step_by(997).copied().collect();
    let common: Vec<_> = universe.iter().step_by(2).copied().collect();
    let started = Instant::now();
    let complement: Vec<_> = universe
        .iter()
        .filter(|d| negative.binary_search(d).is_err())
        .copied()
        .collect();
    let complement_cpu_us = started.elapsed().as_micros();
    assert_eq!(complement, missing);
    let mut original =
        DiskIndexWriter::create_compressed(root.join("postings.bin"), Codec::Learned).await?;
    for (term, docs) in [
        ("all", &universe),
        ("common", &common),
        ("near", &near),
        ("rare", &rare),
        ("the", &negative),
    ] {
        original.append(term, docs.iter().copied()).await?;
    }
    original.finish().await?;
    let started = Instant::now();
    let mut inverse =
        DiskIndexWriter::create_compressed(root.join("complement.bin"), Codec::Learned).await?;
    inverse
        .append("withoutthe", complement.iter().copied())
        .await?;
    inverse.finish().await?;
    let complement_write_us = started.elapsed().as_micros();
    let original = loader::open(root.join("postings.bin")).await?;
    let inverse = loader::open(root.join("complement.bin")).await?;
    let mut catalog = Catalog::new();
    catalog.insert("content", &original);
    catalog.insert("inverse", &inverse);
    println!(
        "universe_docs={},negative_docs={},complement_docs={},complement_cpu_us={},complement_write_us={},complement_file_bytes={},all_postings_file_bytes={}",
        universe.len(),
        negative.len(),
        complement.len(),
        complement_cpu_us,
        complement_write_us,
        std::fs::metadata(root.join("complement.bin"))?.len(),
        std::fs::metadata(root.join("postings.bin"))?.len()
    );
    println!("case,results,difference_median_us,complement_median_us,speedup");
    let mut expected_results = std::collections::HashMap::new();
    for term in ["rare", "common", "all", "near", "the"] {
        let draft = QueryDraft::new();
        let a = draft
            .load("content", term, PostingProperties::NONE)
            .unwrap();
        let b = draft
            .load("content", "the", PostingProperties::NONE)
            .unwrap();
        let inverse = draft
            .load("inverse", "withoutthe", PostingProperties::NONE)
            .unwrap();
        let diff = plan(&a.and_not(&b).unwrap().finish(), &catalog).unwrap();
        let cached = plan(&a.and(&inverse).unwrap().finish(), &catalog).unwrap();
        let expected = count(&diff).await?;
        expected_results.insert(term, expected);
        assert_eq!(expected, count(&cached).await?);
        // Alternate order, one warm-up plus seven samples. Dataset is <2 MiB.
        let mut times = [Vec::new(), Vec::new()];
        for round in 0..8 {
            for k in 0..2 {
                let index = (round + k) % 2;
                let selected = if index == 0 { &diff } else { &cached };
                let mark = Instant::now();
                assert_eq!(count(selected).await?, expected);
                if round > 0 {
                    times[index].push(mark.elapsed().as_secs_f64() * 1e6);
                }
            }
        }
        for values in &mut times {
            values.sort_by(f64::total_cmp);
        }
        let left = times[0][3];
        let right = times[1][3];
        println!(
            "{term},{},{left:.2},{right:.2},{:.2}",
            expected.0,
            left / right
        );
    }
    let preparation = Instant::now();
    let report = catalog
        .prepare_complements(
            universe.clone(),
            [("content".into(), "the".into())],
            engine::query::complement::ComplementOptions {
                max_bytes: 1024 * 1024,
                ..Default::default()
            },
        )
        .await?;
    println!(
        "production_cache_payload_bytes={},production_cache_prepare_us={}",
        report.retained_bytes,
        preparation.elapsed().as_micros()
    );
    println!("case,results,production_cache_median_us");
    for term in ["rare", "common", "all", "near", "the"] {
        let draft = QueryDraft::new();
        let a = draft
            .load("content", term, PostingProperties::NONE)
            .unwrap();
        let b = draft
            .load("content", "the", PostingProperties::NONE)
            .unwrap();
        let cached = plan(&a.and_not(&b).unwrap().finish(), &catalog).unwrap();
        let mut samples = Vec::new();
        let mut found = 0;
        for round in 0..8 {
            let mark = Instant::now();
            let actual = count(&cached).await?;
            assert_eq!(actual, expected_results[term]);
            found = actual.0;
            if round > 0 {
                samples.push(mark.elapsed().as_secs_f64() * 1e6);
            }
        }
        samples.sort_by(f64::total_cmp);
        println!("{term},{found},{:.2}", samples[3]);
    }
    // An inverse is snapshot-specific: a newly live document without the term
    // must be added to the inverse, and a deleted document must disappear.
    let added = DocId::new(999_999).unwrap();
    assert!(negative.binary_search(&added).is_err());
    assert!(complement.binary_search(&added).is_err());
    println!(
        "snapshot_check=newly_live_absent_term_document_requires_new_complement;deleted_doc_ids_not_in_universe"
    );
    Ok(())
}
fn main() -> io::Result<()> {
    let root = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/hdd/search-engine/benchmarks/and-not-complement".into());
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()?
        .block_on(run(Path::new(&root)))
}
