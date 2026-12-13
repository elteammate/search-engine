//! Offline construction with bounded posting runs; reusable disk-backed opening.
use super::{Corpus, FieldInfo, Info};
use engine::{
    Document,
    index::{builder::DiskIndexWriter, format::ENTRY_SIZE, loader, storage::learned::Codec},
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
    #[serde(default)]
    analyzer: String,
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
    if manifest.version != 5 || manifest.analyzer != engine::tokenizer::ANALYZER_ID {
        return Err(invalid(
            "incompatible corpus tokenizer/version: rebuild into a NEW /hdd/search-engine/ directory with this binary; existing index is unchanged",
        ));
    }
    let documents = Arc::new(super::documents::Documents::open(
        directory,
        manifest.documents,
    )?);
    let mut title = Vec::new();
    let mut content = Vec::new();
    for (field, count, index) in [
        ("title", manifest.title_files, &mut title),
        ("content", manifest.content_files, &mut content),
    ] {
        if count == 0 {
            return Err(invalid("missing posting files"));
        }
        for shard in 0..count {
            index.push(
                loader::open_shared(directory.join(format!("{field}-{shard}.bin")))
                    .await?
                    .bind()?,
            );
        }
    }
    Ok(Corpus {
        snapshot: Default::default(),
        auxiliary: None,
        documents,
        title: super::FieldIndex::Disk(title),
        content: super::FieldIndex::Disk(content),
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
            storage: "SIMD compressed disk postings · RAM S+ skips",
            worker: "query-worker",
            auxiliary: Default::default(),
        },
    })
}

fn spill(
    map: &mut HashMap<engine::Term, Vec<u32>>,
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
fn next(reader: &mut BufReader<File>) -> io::Result<Option<(engine::Term, u32)>> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let (term, id) = line
        .trim_end_matches('\n')
        // Unicode word segments can contain a tab before an extending mark.
        // Only the final tab separates the term from its document ID.
        .rsplit_once('\t')
        .ok_or_else(|| invalid("bad posting run"))?;
    Ok(Some((
        engine::Term::new(term),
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
            eprintln!(
                "Compacted {field} pass {pass} group {} of {}",
                group + 1,
                paths.len().div_ceil(64)
            );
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
    let mut writer = DiskIndexWriter::create_compressed(
        directory.join(format!("{field}-{shard}.bin")),
        Codec::Learned,
    )
    .await?;
    let mut term = engine::Term::default();
    let mut ids = Vec::new();
    let mut count = 0;
    while let Some(Reverse((key, id, source))) = heap.pop() {
        if key != term && !ids.is_empty() {
            if directory_bytes > 0 && directory_bytes + ENTRY_SIZE + term.len() > directory_budget {
                writer.finish().await?;
                shard += 1;
                writer = DiskIndexWriter::create_compressed(
                    directory.join(format!("{field}-{shard}.bin")),
                    Codec::Learned,
                )
                .await?;
                directory_bytes = 0;
            }
            directory_bytes += ENTRY_SIZE + term.len();
            writer
                .append(std::mem::take(&mut term), ids.drain(..))
                .await?;
            count += 1;
            if count % 100_000 == 0 {
                eprintln!("  {field}: {count} lists across {} files", shard + 1);
            }
        }
        term = key;
        let id = engine::core::DocId::new(
            u32::try_from(id).map_err(|_| invalid("document ID exceeds 32 bits"))?,
        )
        .ok_or_else(|| io::Error::other("zero document ID"))?;
        if ids.last() != Some(&id) {
            ids.push(id);
        }
        if let Some((key, id)) = next(&mut readers[source])? {
            heap.push(Reverse((key, id, source)));
        }
    }
    if !ids.is_empty() {
        if directory_bytes > 0 && directory_bytes + ENTRY_SIZE + term.len() > directory_budget {
            writer.finish().await?;
            shard += 1;
            writer = DiskIndexWriter::create_compressed(
                directory.join(format!("{field}-{shard}.bin")),
                Codec::Learned,
            )
            .await?;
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
    let mut docs = super::documents::DocumentWriter::create(directory)?;
    let mut wiki = String::from("unknown");
    let mut maps = [HashMap::new(), HashMap::new()];
    let mut paths = [vec![], vec![]];
    let fields = ["title", "content"];
    let mut pairs = 0;
    let input: Box<dyn BufRead> = if source.extension().is_some_and(|e| e == "zst") {
        Box::new(BufReader::new(zstd::stream::read::Decoder::new(
            File::open(source)?,
        )?))
    } else {
        Box::new(BufReader::new(File::open(source)?))
    };
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let doc: Document = serde_json::from_str(&line).map_err(io::Error::other)?;
        if doc.id == 0 {
            return Err(invalid(
                "compressed document IDs must be nonzero and fit 32 bits",
            ));
        }
        if docs.len() == 0 {
            wiki = if doc.url.starts_with("https://en.wikipedia.org/") {
                "enwiki".into()
            } else if doc.url.starts_with("https://simple.wikipedia.org/") {
                "simplewiki".into()
            } else {
                "unknown".into()
            };
        }
        if doc.url.starts_with("https://fr.wikipedia.org/") {
            wiki = if wiki == "enwiki" || wiki == "enwiki+frwiki" {
                "enwiki+frwiki".into()
            } else {
                "frwiki".into()
            };
        } else if doc.url.starts_with("https://en.wikipedia.org/") && wiki == "frwiki" {
            wiki = "enwiki+frwiki".into();
        }
        docs.push(doc.id, line.as_bytes())?;
        for (field, text) in [&doc.title, &doc.text].into_iter().enumerate() {
            let tokens: HashSet<_> = engine::tokenizer::tokenize(text).collect();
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
        if docs.len() % 10_000 == 0 {
            eprintln!("Tokenized {} documents", docs.len());
        }
    }
    for i in 0..2 {
        spill(&mut maps[i], directory, fields[i], &mut paths[i])?;
    }
    let documents = docs.len();
    docs.finish(directory)?;
    finish_index(source, directory, wiki, documents, paths).await
}

// Merge-only recovery uses hard-linked inputs in a fresh directory. Original
// spill runs and the complete document store remain untouched.
#[derive(Deserialize)]
struct MergePlan {
    source: PathBuf,
    wiki: String,
    analyzer: String,
    documents: usize,
    title: Vec<String>,
    content: Vec<String>,
}

pub async fn resume(directory: &Path, plan: &Path) -> io::Result<()> {
    let plan: MergePlan = serde_json::from_reader(File::open(plan)?).map_err(io::Error::other)?;
    if plan.analyzer != engine::tokenizer::ANALYZER_ID
        || plan.documents == 0
        || directory.join("manifest.json").exists()
    {
        return Err(invalid("invalid or already completed merge recovery"));
    }
    // Validate all IDs, offsets and the count before touching saved run aliases.
    drop(super::documents::Documents::open(
        directory,
        plan.documents,
    )?);
    let mut paths = [Vec::new(), Vec::new()];
    for (field, names) in [plan.title, plan.content].into_iter().enumerate() {
        if names.is_empty() {
            return Err(invalid("empty merge recovery field"));
        }
        for name in names {
            if Path::new(&name).file_name().and_then(|n| n.to_str()) != Some(&name)
                || !name.starts_with(if field == 0 {
                    "title-source-"
                } else {
                    "content-source-"
                })
                || !name.ends_with(".run")
            {
                return Err(invalid("unsafe merge recovery run name"));
            }
            let path = directory.join(name);
            if !path.is_file() || path.metadata()?.len() == 0 {
                return Err(invalid("missing or empty merge recovery input"));
            }
            paths[field].push(path);
        }
    }
    eprintln!("Resuming saved postings for {} documents", plan.documents);
    finish_index(&plan.source, directory, plan.wiki, plan.documents, paths).await
}

async fn finish_index(
    source: &Path,
    directory: &Path,
    wiki: String,
    documents: usize,
    mut paths: [Vec<PathBuf>; 2],
) -> io::Result<()> {
    let paths = [
        compact(std::mem::take(&mut paths[0]), directory, "title")?,
        compact(std::mem::take(&mut paths[1]), directory, "content")?,
    ];
    let (title_terms, title_files) = merge(&paths[0], directory, "title", 64 * 1024 * 1024).await?;
    let (content_terms, content_files) =
        merge(&paths[1], directory, "content", 64 * 1024 * 1024).await?;
    let manifest = Manifest {
        wiki,
        version: 5,
        analyzer: engine::tokenizer::ANALYZER_ID.into(),
        title_files,
        content_files,
        documents,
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
        documents
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn posting_run_preserves_embedded_tab_and_parses_final_document_id() {
        let path = std::env::temp_dir().join(format!("posting-tab-{}.run", std::process::id()));
        fs::write(&path, "\t\u{0cc6}\t22967\nordinary\t42\n").unwrap();
        let mut reader = BufReader::new(File::open(&path).unwrap());
        assert_eq!(
            next(&mut reader).unwrap(),
            Some((engine::Term::new("\t\u{0cc6}"), 22967))
        );
        assert_eq!(
            next(&mut reader).unwrap(),
            Some((engine::Term::new("ordinary"), 42))
        );
        assert_eq!(next(&mut reader).unwrap(), None);
        fs::remove_file(path).unwrap();
    }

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
        let source = root.join("input.jsonl.zst");
        let directory = root.join("index");
        let mut out = zstd::stream::write::Encoder::new(File::create(&source).unwrap(), 3).unwrap();
        for id in [engine::index::storage::learned::MAX_ID, 2, 1] {
            writeln!(out,"{}",serde_json::json!({"id":id,"title":"Rust","text":format!("search search systems Straße cafe\u{0301} ＲＵＳＴ {}",if id==2 {"rare"}else{""}),"url":"https://en.wikipedia.org/wiki/Rust"})).unwrap();
        }
        out.finish().unwrap();
        monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap()
            .block_on(async {
                build(&source, &directory).await.unwrap();
                fs::remove_file(&source).unwrap();
                let mut corpus = open(&directory).await.unwrap();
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
                    [1, 2, engine::index::storage::learned::MAX_ID]
                        .map(|id| engine::core::DocId::new(id).unwrap())
                );
                assert!(result.trace_complete);
                let normalized = corpus.run(super::super::RunRequest {
                    script:r#"load(CONTENT,"STRASSE",NONE) & load(CONTENT,"CAFÉ",NONE) & load(CONTENT,"rust",NONE)"#.into(),
                    level:engine::tracing::RecordingLevel::Profile,result_limit:10,batch_size:2,
                },std::time::Duration::ZERO).await;
                assert!(normalized.error.is_none());
                assert_eq!(normalized.results,result.results);

                corpus.prepare_auxiliary(&super::super::auxiliary::AuxConfig {
                    terms:vec![("content".into(),"rare".into())],max_bytes:1024*1024,min_df:0.3,
                    timeout:std::time::Duration::from_secs(5),max_work:10_000,
                }).await.unwrap();
                assert!(corpus.info.auxiliary.ready);
                assert_eq!(corpus.info.auxiliary.prepared,["content:rare"]);
                for _ in 0..3 {
                    let aux_result=corpus.run(super::super::RunRequest {
                        script:r#"load(CONTENT,"rust",NONE).and_not(load(CONTENT,"rare",NONE))"#.into(),
                        level:engine::tracing::RecordingLevel::Profile,result_limit:10,batch_size:2,
                    },std::time::Duration::ZERO).await;
                    assert!(aux_result.error.is_none());
                    assert!(aux_result.plan_text.contains("[complement]"));
                    assert_eq!(aux_result.results,[1,engine::index::storage::learned::MAX_ID].map(|id|engine::core::DocId::new(id).unwrap()));
                }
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

#[cfg(test)]
mod analyzer_compatibility_tests {
    use super::*;
    #[test]
    fn rejects_old_analyzers_without_modifying_the_manifest() {
        let root = std::env::temp_dir().join(format!("analyzer-version-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("manifest.json");
        let bytes=br#"{"wiki":"test","version":4,"documents":0,"title_terms":0,"content_terms":0,"source":"missing","title_files":1,"content_files":1}"#;
        fs::write(&path, bytes).unwrap();
        monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap()
            .block_on(async {
                let error = open(&root).await.err().unwrap();
                assert!(error.to_string().contains("tokenizer"));
            });
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_dir_all(root).unwrap();
    }
}
