//! Offline construction with bounded posting runs; reusable disk-backed opening.
use super::{Corpus, FieldInfo, Info, documents::ResultRow};
use engine::{
    Document,
    index::{builder::DiskIndexWriter, loader},
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

// Large sequential buffers reduce seek pressure during HDD merge passes.
const RUN_BUFFER_BYTES: usize = 1024 * 1024;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
#[derive(Serialize, Deserialize)]
struct Manifest {
    wiki: String,
    version: u32,
    documents: usize,
    title_terms: usize,
    content_terms: usize,
    source: String,
    title_files: usize,
    content_files: usize,
}

pub async fn open(directory: &Path) -> io::Result<Corpus> {
    let manifest: Manifest = serde_json::from_reader(File::open(directory.join("manifest.json"))?)
        .map_err(io::Error::other)?;
    if manifest.version != 2 {
        return Err(invalid("unsupported corpus version"));
    }
    let documents = Arc::new(super::documents::Documents::open(
        directory,
        manifest.documents,
    )?);
    let mut title = Default::default();
    let mut content = Default::default();
    for (field, count, index) in [
        ("title", manifest.title_files, &mut title),
        ("content", manifest.content_files, &mut content),
    ] {
        if count == 0 {
            return Err(invalid("missing posting files"));
        }
        for shard in 0..count {
            loader::open_into(directory.join(format!("{field}-{shard}.bin")), index).await?;
        }
    }
    Ok(Corpus {
        documents,
        title,
        content,
        info: Info {
            wiki: manifest.wiki,
            documents: manifest.documents,
            fields: vec![
                FieldInfo {
                    name: "title".into(),
                    terms: manifest.title_terms,
                },
                FieldInfo {
                    name: "content".into(),
                    terms: manifest.content_terms,
                },
            ],
            storage: "Sequential disk postings · on-disk document snippets",
            worker: "query-worker",
        },
    })
}

fn spill(
    map: &mut HashMap<String, Vec<u64>>,
    directory: &Path,
    field: &str,
    paths: &mut Vec<PathBuf>,
) -> io::Result<()> {
    if map.is_empty() {
        return Ok(());
    }
    let path = directory.join(format!("{field}-{}.run", paths.len()));
    let mut output = BufWriter::with_capacity(RUN_BUFFER_BYTES, File::create(&path)?);
    let mut terms: Vec<_> = map.drain().collect();
    terms.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for (term, mut ids) in terms {
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            writeln!(output, "{term}\t{id}")?;
        }
    }
    output.flush()?;
    paths.push(path);
    Ok(())
}
fn next(reader: &mut BufReader<File>) -> io::Result<Option<(String, u64)>> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let (term, id) = line
        .trim_end_matches('\n')
        .split_once('\t')
        .ok_or_else(|| invalid("bad posting run"))?;
    Ok(Some((
        term.to_owned(),
        id.parse().map_err(|_| invalid("bad posting ID"))?,
    )))
}
// Multi-pass fan-in bounds open files even when building a full dump.
fn compact(mut paths: Vec<PathBuf>, directory: &Path, field: &str) -> io::Result<Vec<PathBuf>> {
    let mut pass = 0;
    while paths.len() > 64 {
        let mut output_paths = Vec::new();
        for (group, chunk) in paths.chunks(64).enumerate() {
            let output_path = directory.join(format!("{field}-merge-{pass}-{group}.run"));
            let mut output =
                BufWriter::with_capacity(RUN_BUFFER_BYTES, File::create(&output_path)?);
            let mut readers: Vec<_> = chunk
                .iter()
                .map(|p| File::open(p).map(|file| BufReader::with_capacity(RUN_BUFFER_BYTES, file)))
                .collect::<io::Result<_>>()?;
            let mut heap = BinaryHeap::new();
            for (i, reader) in readers.iter_mut().enumerate() {
                if let Some((term, id)) = next(reader)? {
                    heap.push(Reverse((term, id, i)));
                }
            }
            let mut previous = None;
            while let Some(Reverse((term, id, i))) = heap.pop() {
                if previous
                    .as_ref()
                    .is_none_or(|(old_term, old_id)| old_term != &term || *old_id != id)
                {
                    writeln!(output, "{term}\t{id}")?;
                    previous = Some((term, id));
                }
                if let Some((term, id)) = next(&mut readers[i])? {
                    heap.push(Reverse((term, id, i)));
                }
            }
            output.flush()?;
            drop(readers);
            for path in chunk {
                fs::remove_file(path)?;
            }
            output_paths.push(output_path);
        }
        paths = output_paths;
        pass += 1;
    }
    Ok(paths)
}

async fn merge(
    paths: &[PathBuf],
    directory: &Path,
    field: &str,
    directory_budget: usize,
) -> io::Result<(usize, usize)> {
    let mut readers: Vec<_> = paths
        .iter()
        .map(|p| File::open(p).map(|file| BufReader::with_capacity(RUN_BUFFER_BYTES, file)))
        .collect::<io::Result<_>>()?;
    let mut heap = BinaryHeap::new();
    for (i, reader) in readers.iter_mut().enumerate() {
        if let Some((term, id)) = next(reader)? {
            heap.push(Reverse((term, id, i)));
        }
    }
    let mut shard = 0;
    let mut directory_bytes = 0;
    let mut writer =
        DiskIndexWriter::create(directory.join(format!("{field}-{shard}.bin"))).await?;
    let mut term = String::new();
    let mut ids = Vec::new();
    let mut count = 0;
    while let Some(Reverse((key, id, source))) = heap.pop() {
        if key != term && !ids.is_empty() {
            if directory_bytes > 0 && directory_bytes + 40 + term.len() > directory_budget {
                writer.finish().await?;
                shard += 1;
                writer =
                    DiskIndexWriter::create(directory.join(format!("{field}-{shard}.bin"))).await?;
                directory_bytes = 0;
            }
            directory_bytes += 40 + term.len();
            writer
                .append(std::mem::take(&mut term), ids.drain(..))
                .await?;
            count += 1;
            if count % 100_000 == 0 {
                eprintln!("  {field}: {count} lists across {} files", shard + 1);
            }
        }
        term = key;
        let id =
            engine::core::DocId::new(id).ok_or_else(|| io::Error::other("zero document ID"))?;
        if ids.last() != Some(&id) {
            ids.push(id);
        }
        if let Some((key, id)) = next(&mut readers[source])? {
            heap.push(Reverse((key, id, source)));
        }
    }
    if !ids.is_empty() {
        if directory_bytes > 0 && directory_bytes + 40 + term.len() > directory_budget {
            writer.finish().await?;
            shard += 1;
            writer =
                DiskIndexWriter::create(directory.join(format!("{field}-{shard}.bin"))).await?;
        }
        writer.append(term, ids).await?;
        count += 1;
    }
    writer.finish().await?;
    drop(readers);
    for path in paths {
        fs::remove_file(path)?;
    }
    Ok((count, shard + 1))
}

/// A manifest is published only after all files finish. Failed directories are
/// never opened as indexes. The destination must be new.
pub async fn build(source: &Path, directory: &Path) -> io::Result<()> {
    fs::create_dir(directory)?;
    let mut docs = BufWriter::new(File::create(directory.join("documents.jsonl"))?);
    let mut offset = 0u64;
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut wiki = String::from("unknown");
    let mut maps = [HashMap::new(), HashMap::new()];
    let mut paths = [vec![], vec![]];
    let fields = ["title", "content"];
    let mut pairs = 0;
    for line in BufReader::new(File::open(source)?).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let doc: Document = serde_json::from_str(&line).map_err(io::Error::other)?;
        if doc.id == 0 {
            return Err(invalid("zero document ID"));
        }
        if entries.is_empty() {
            wiki = if doc.url.starts_with("https://en.wikipedia.org/") {
                "enwiki".into()
            } else if doc.url.starts_with("https://simple.wikipedia.org/") {
                "simplewiki".into()
            } else {
                "unknown".into()
            };
        }
        if !seen.insert(doc.id) {
            return Err(invalid("duplicate document ID"));
        }
        let row = ResultRow {
            id: doc.id.to_string(),
            title: doc.title.clone(),
            url: doc.url.clone(),
            snippet: doc.text.chars().take(260).collect(),
        };
        let bytes = serde_json::to_vec(&row).map_err(io::Error::other)?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(invalid("document row too large"));
        }
        docs.write_all(&bytes)?;
        docs.write_all(b"\n")?;
        entries.push((doc.id, offset, bytes.len() as u64));
        offset += bytes.len() as u64 + 1;
        for (field, text) in [&doc.title, &doc.text].into_iter().enumerate() {
            let tokens: HashSet<_> = text
                .split(|c: char| !c.is_alphanumeric())
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase)
                .collect();
            pairs += tokens.len();
            for token in tokens {
                maps[field]
                    .entry(token)
                    .or_insert_with(Vec::new)
                    .push(doc.id);
            }
        }
        // Bound temporary posting memory independently of corpus size.
        if pairs >= 250_000 {
            for i in 0..2 {
                spill(&mut maps[i], directory, fields[i], &mut paths[i])?;
            }
            pairs = 0;
        }
        if entries.len() % 10_000 == 0 {
            eprintln!("Tokenized {} documents", entries.len());
        }
    }
    for i in 0..2 {
        spill(&mut maps[i], directory, fields[i], &mut paths[i])?;
    }
    docs.flush()?;
    docs.get_ref().sync_all()?;
    entries.sort_unstable_by_key(|e| e.0);
    let mut index = BufWriter::new(File::create(directory.join("documents.idx"))?);
    for &(id, offset, len) in &entries {
        for n in [id, offset, len] {
            index.write_all(&n.to_le_bytes())?;
        }
    }
    index.flush()?;
    index.get_ref().sync_all()?;
    let paths = [
        compact(std::mem::take(&mut paths[0]), directory, "title")?,
        compact(std::mem::take(&mut paths[1]), directory, "content")?,
    ];
    let (title_terms, title_files) = merge(&paths[0], directory, "title", 64 * 1024 * 1024).await?;
    let (content_terms, content_files) =
        merge(&paths[1], directory, "content", 64 * 1024 * 1024).await?;
    let manifest = Manifest {
        wiki,
        version: 2,
        title_files,
        content_files,
        documents: entries.len(),
        title_terms,
        content_terms,
        source: source.display().to_string(),
    };
    let mut output = File::create(directory.join("manifest.json.part"))?;
    serde_json::to_writer_pretty(&mut output, &manifest)?;
    output.sync_all()?;
    fs::rename(
        directory.join("manifest.json.part"),
        directory.join("manifest.json"),
    )?;
    File::open(directory)?.sync_all()?;
    eprintln!(
        "Disk index ready: {} documents, {title_terms} title terms, {content_terms} content terms",
        entries.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disk_corpus_survives_reopen_without_source_and_keeps_ids_exact() {
        let root = std::env::temp_dir().join(format!(
            "disk-corpus-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let source = root.join("input.jsonl");
        let directory = root.join("index");
        let mut out = File::create(&source).unwrap();
        for id in [u64::MAX, 2, 1] {
            writeln!(out,"{}",serde_json::json!({"id":id,"title":"Rust","text":"search search systems","url":"https://en.wikipedia.org/wiki/Rust"})).unwrap();
        }
        drop(out);
        monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap()
            .block_on(async {
                build(&source, &directory).await.unwrap();
                fs::remove_file(&source).unwrap();
                let corpus = open(&directory).await.unwrap();
                assert_eq!(corpus.info.documents, 3);
                let result = corpus
                    .run(
                        super::super::RunRequest {
                            script: "load(CONTENT, \"search\", NONE)".into(),
                            level: engine::tracing::RecordingLevel::Full,
                            result_limit: 10,
                            batch_size: 2,
                        },
                        std::time::Duration::ZERO,
                    )
                    .await;
                assert!(result.error.is_none());
                assert_eq!(
                    result.results,
                    [1, 2, u64::MAX].map(|id| engine::core::DocId::new(id).unwrap())
                );
                assert!(result.trace_complete);
                assert!(build(&source, &directory).await.is_err());
            });
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn multi_pass_merge_deduplicates_and_sorts_runs() {
        let root = std::env::temp_dir().join(format!("posting-merge-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut paths = vec![];
        for n in 1..=65 {
            let path = root.join(format!("{n}.run"));
            fs::write(&path, format!("a\t1\nb\t{n}\n")).unwrap();
            paths.push(path);
        }
        let paths = compact(paths, &root, "test").unwrap();
        assert_eq!(paths.len(), 2);
        monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap()
            .block_on(async {
                assert_eq!(merge(&paths, &root, "index", 41).await.unwrap(), (2, 2));
                let mut index = loader::open(root.join("index-0.bin")).await.unwrap();
                loader::open_into(root.join("index-1.bin"), &mut index)
                    .await
                    .unwrap();
                assert_eq!(index.get("a").unwrap().metadata().num_docs, 1);
                assert_eq!(index.get("b").unwrap().metadata().num_docs, 65);
            });
        fs::remove_dir_all(root).unwrap();
    }
}
