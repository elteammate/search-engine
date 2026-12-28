//! Offline construction with bounded posting runs; reusable disk-backed opening.
use super::{
    Corpus, CorpusInfo, FieldIndex,
    documents::{DocumentWriter, Documents},
};
use crate::{
    Document, Term,
    core::DocId,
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

pub(super) async fn open(directory: &Path) -> io::Result<Corpus> {
    let manifest: Manifest = serde_json::from_reader(File::open(directory.join("manifest.json"))?)
        .map_err(io::Error::other)?;
    if manifest.version != 5 || manifest.analyzer != crate::tokenizer::ANALYZER_ID {
        return Err(invalid(
            "incompatible corpus tokenizer/version: rebuild into a NEW /hdd/search-engine/ directory with this binary; existing index is unchanged",
        ));
    }

    let documents = Arc::new(Documents::open(directory, manifest.documents)?);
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
        title: FieldIndex::Disk(title),
        content: FieldIndex::Disk(content),
        info: CorpusInfo {
            wiki: manifest.wiki,
            documents: manifest.documents,
            title_terms: manifest.title_terms,
            content_terms: manifest.content_terms,
            auxiliary: Default::default(),
        },
    })
}

/// Only a run created by this build may be unlinked after a successful merge.
struct Run {
    path: PathBuf,
    temporary: bool,
}

fn discard_temporary(runs: &[Run]) -> io::Result<()> {
    for run in runs.iter().filter(|r| r.temporary) {
        fs::remove_file(&run.path)?;
    }

    Ok(())
}

fn spill(
    map: &mut HashMap<Term, Vec<u32>>,
    directory: &Path,
    field: &str,
    paths: &mut Vec<Run>,
) -> io::Result<()> {
    if map.is_empty() {
        return Ok(());
    }

    let path = directory.join(format!("{field}-{}.run", paths.len()));
    let mut output = BufWriter::with_capacity(RUN_BUFFER_BYTES, File::create_new(&path)?);
    let mut terms: Vec<_> = map.drain().collect();
    terms.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    for (term, mut ids) in terms {
        ids.sort_unstable();
        for id in ids {
            writeln!(output, "{term}\t{id}")?;
        }
    }
    output.flush()?;
    paths.push(Run {
        path,
        temporary: true,
    });
    Ok(())
}

#[derive(Default)]
struct Merge {
    readers: Vec<BufReader<File>>,
    heap: BinaryHeap<Reverse<(Term, DocId, usize)>>,
    line: String,
}

impl Merge {
    fn open(runs: &[Run]) -> io::Result<Self> {
        let mut merged = Self::default();
        for (i, run) in runs.iter().enumerate() {
            merged.readers.push(BufReader::with_capacity(
                RUN_BUFFER_BYTES,
                File::open(&run.path)?,
            ));
            merged.read(i)?;
        }

        Ok(merged)
    }

    fn read(&mut self, i: usize) -> io::Result<()> {
        self.line.clear();
        if self.readers[i].read_line(&mut self.line)? != 0 {
            // A Unicode term can contain a tab before an extending mark.
            let (term, id) = self
                .line
                .strip_suffix('\n')
                .and_then(|row| row.rsplit_once('\t'))
                .filter(|(term, _)| !term.is_empty())
                .ok_or_else(|| invalid("bad or truncated posting run"))?;
            let id = id.parse::<DocId>().map_err(|_| invalid("bad posting ID"))?;
            self.heap.push(Reverse((Term::new(term), id, i)));
        }

        Ok(())
    }

    /// Refill the winning input before returning a row. The new minimum
    /// reveals duplicates both within a run and across run boundaries.
    fn pop(&mut self) -> io::Result<Option<(Term, DocId)>> {
        while let Some(Reverse((term, id, i))) = self.heap.pop() {
            self.read(i)?;
            if let Some(Reverse((key, next, _))) = self.heap.peek() {
                match (key, *next).cmp(&(&term, id)) {
                    std::cmp::Ordering::Less => return Err(invalid("unordered posting run")),
                    std::cmp::Ordering::Equal => continue,
                    std::cmp::Ordering::Greater => {}
                }
            }

            return Ok(Some((term, id)));
        }

        Ok(None)
    }
}

// Bound fan-in even when building a full dump.
fn compact(mut runs: Vec<Run>, directory: &Path, field: &str) -> io::Result<Vec<Run>> {
    let mut pass = 0;
    while runs.len() > 64 {
        let mut next = Vec::new();
        for (group, chunk) in runs.chunks(64).enumerate() {
            let path = directory.join(format!("{field}-merge-{pass}-{group}.run"));
            let mut output = BufWriter::with_capacity(RUN_BUFFER_BYTES, File::create_new(&path)?);
            let mut merged = Merge::open(chunk)?;

            while let Some((term, id)) = merged.pop()? {
                writeln!(output, "{term}\t{id}")?;
            }
            output.flush()?;
            discard_temporary(chunk)?;
            next.push(Run {
                path,
                temporary: true,
            });
            eprintln!(
                "Compacted {field} pass {pass} group {} of {}",
                group + 1,
                runs.len().div_ceil(64)
            );
        }
        runs = next;
        pass += 1;
    }

    Ok(runs)
}

async fn merge(
    runs: &[Run],
    directory: &Path,
    field: &str,
    directory_budget: usize,
    live: Option<&[DocId]>,
) -> io::Result<(usize, usize)> {
    let mut merged = Merge::open(runs)?;
    let create = |shard| {
        DiskIndexWriter::create_compressed(
            directory.join(format!("{field}-{shard}.bin")),
            Codec::Learned,
        )
    };

    let mut shard = 0;
    let mut directory_bytes = 0;
    let mut writer = create(shard).await?;
    let mut ids = Vec::new();
    let mut count = 0;

    while let Some((term, first)) = merged.pop()? {
        ids.clear();
        ids.push(first);

        while merged
            .heap
            .peek()
            .is_some_and(|Reverse((key, ..))| key == &term)
        {
            ids.push(merged.pop()?.unwrap().1);
        }

        if let Some(live) = live
            && ids.iter().any(|id| live.binary_search(id).is_err())
        {
            return Err(invalid("saved posting refers to an unknown document"));
        }

        let entry = ENTRY_SIZE + term.len();
        if directory_bytes != 0 && directory_bytes + entry > directory_budget {
            writer.finish().await?;
            shard += 1;
            writer = create(shard).await?;
            directory_bytes = 0;
        }
        directory_bytes += entry;
        writer.append(term, &ids).await?;
        count += 1;

        if count % 100_000 == 0 {
            eprintln!("  {field}: {count} lists across {} files", shard + 1);
        }
    }
    writer.finish().await?;
    discard_temporary(runs)?;
    Ok((count, shard + 1))
}

/// A manifest is published only after all files finish. Failed directories are
/// never opened as indexes. The destination must be new.
pub async fn build(source: &Path, directory: &Path) -> io::Result<()> {
    let directory = &crate::publication::destination(directory)?;
    fs::create_dir(directory)?;
    let mut docs = DocumentWriter::create(directory)?;
    let mut wiki = "unknown";
    let mut maps = [HashMap::<Term, Vec<u32>>::new(), HashMap::new()];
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

        let en = doc.url.starts_with("https://en.wikipedia.org/");
        let fr = doc.url.starts_with("https://fr.wikipedia.org/");
        wiki = match wiki {
            "frwiki" if en => "enwiki+frwiki",
            "enwiki" | "enwiki+frwiki" if fr => "enwiki+frwiki",
            _ if fr => "frwiki",
            _ if docs.len() == 0 && en => "enwiki",
            _ if docs.len() == 0 && doc.url.starts_with("https://simple.wikipedia.org/") => {
                "simplewiki"
            }
            _ => wiki,
        };
        docs.push(doc.id, line.as_bytes())?;

        // A spill never splits a document. Repeated tokens therefore see
        // this ID at the tail without a second per-document term set.
        for (map, text) in maps.iter_mut().zip([&doc.title, &doc.text]) {
            for token in crate::tokenizer::tokenize(text) {
                let ids = map.entry(token).or_default();
                if ids.last() != Some(&doc.id) {
                    ids.push(doc.id);
                    pairs += 1;
                }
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
    finish_index(source, directory, wiki, documents, paths, None).await
}

#[derive(Deserialize)]
struct MergePlan {
    source: PathBuf,
    wiki: String,
    analyzer: String,
    documents: usize,
    title: Vec<String>,
    content: Vec<String>,
}

/// Finish an incomplete index using a saved plan and a complete document
/// store. The caller supplies sorted runs from the same build. Recovery
/// leaves these inputs intact, including on error.
pub async fn resume(directory: &Path, plan: &Path) -> io::Result<()> {
    let directory = &crate::publication::destination(directory)?;
    let plan: MergePlan = serde_json::from_reader(File::open(plan)?).map_err(io::Error::other)?;

    if plan.analyzer != crate::tokenizer::ANALYZER_ID
        || plan.documents == 0
        || directory.join("manifest.json").try_exists()?
    {
        return Err(invalid("invalid or already completed merge recovery"));
    }

    let live = Documents::open(directory, plan.documents)?.live_ids(usize::MAX)?;
    let mut paths = [Vec::new(), Vec::new()];

    for ((field, names), runs) in [("title", plan.title), ("content", plan.content)]
        .into_iter()
        .zip(&mut paths)
    {
        if names.is_empty() {
            return Err(invalid("empty merge recovery field"));
        }

        let prefix = format!("{field}-source-");
        let mut seen = HashSet::new();

        for name in &names {
            if Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name)
                || !name.starts_with(&prefix)
                || !name.ends_with(".run")
                || !seen.insert(name)
            {
                return Err(invalid("unsafe merge recovery run name"));
            }

            let path = directory.join(name);
            let metadata = path.symlink_metadata()?;

            if !metadata.is_file() || metadata.len() == 0 {
                return Err(invalid("missing or empty merge recovery input"));
            }
            runs.push(Run {
                path,
                temporary: false,
            });
        }
    }
    eprintln!("Resuming saved postings for {} documents", plan.documents);
    finish_index(
        &plan.source,
        directory,
        &plan.wiki,
        plan.documents,
        paths,
        Some(&live),
    )
    .await
}

async fn finish_index(
    source: &Path,
    directory: &Path,
    wiki: &str,
    documents: usize,
    [titles, contents]: [Vec<Run>; 2],
    live: Option<&[DocId]>,
) -> io::Result<()> {
    let mut output = File::create_new(directory.join("manifest.json.part"))?;
    let finish = async |runs, field| {
        let runs = compact(runs, directory, field)?;
        merge(&runs, directory, field, 64 * 1024 * 1024, live).await
    };

    let (title_terms, title_files) = finish(titles, "title").await?;
    let (content_terms, content_files) = finish(contents, "content").await?;
    let manifest = Manifest {
        wiki: wiki.to_owned(),
        version: 5,
        analyzer: crate::tokenizer::ANALYZER_ID.into(),
        title_files,
        content_files,
        documents,
        title_terms,
        content_terms,
        source: source.display().to_string(),
    };
    serde_json::to_writer_pretty(&mut output, &manifest)?;
    output.sync_all()?;
    crate::publication::publish(
        &directory.join("manifest.json.part"),
        &directory.join("manifest.json"),
    )?;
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
        let run = Run {
            path: path.clone(),
            temporary: false,
        };

        let mut merged = Merge::open(&[run]).unwrap();
        assert_eq!(
            merged.pop().unwrap(),
            Some((Term::new("\t\u{0cc6}"), DocId::new(22967).unwrap()))
        );
        assert_eq!(
            merged.pop().unwrap(),
            Some((Term::new("ordinary"), DocId::new(42).unwrap()))
        );
        assert_eq!(merged.pop().unwrap(), None);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn multi_pass_merge_deduplicates_and_sorts_runs() {
        let root = std::env::temp_dir().join(format!("posting-merge-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut paths = vec![];

        for n in 1..=65 {
            let path = root.join(format!("{n}.run"));
            fs::write(&path, format!("a\t1\nb\t{n}\n")).unwrap();
            paths.push(Run {
                path,
                temporary: true,
            });
        }

        let paths = compact(paths, &root, "test").unwrap();
        assert_eq!(paths.len(), 2);
        monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap()
            .block_on(async {
                assert_eq!(
                    merge(&paths, &root, "index", 41, None).await.unwrap(),
                    (2, 2)
                );
                let mut index = loader::open(root.join("index-0.bin")).await.unwrap();
                loader::open_into(root.join("index-1.bin"), &mut index)
                    .await
                    .unwrap();
                assert_eq!(index.get("a").unwrap().num_docs(), 1);
                assert_eq!(index.get("b").unwrap().num_docs(), 65);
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
