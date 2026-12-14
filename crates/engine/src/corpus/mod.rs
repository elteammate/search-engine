//! A Wikipedia corpus bound to one Monoio runtime.
//!
//! [`Corpus::open`] reads a JSONL file into RAM or reopens an immutable disk
//! directory. Keep the corpus and its posting cursors on that runtime. The
//! [`Documents`] handle can be shared with synchronous readers on other threads.
//! Building and resuming disk indexes are separate, explicit operations.
//!
//! ```
//! use engine::{Index, corpus::{Corpus, QueryRequest}, tracing::NoopTracer};
//!
//! let input = r#"{"id":7,"title":"Café","text":"Art","url":""}"#;
//! let corpus = Corpus::from_index(Index::from_jsonl(input.as_bytes())?)?;
//! let request = QueryRequest::new(r#"load(TITLE,"café",NONE)"#, 10, 4)?;
//! let result = monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
//!     .build()?.block_on(corpus.run(&request, &NoopTracer));
//! assert!(result.error.is_none());
//! assert_eq!(result.results[0].get(), 7);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod auxiliary;
mod disk;
mod documents;
mod run;

pub use auxiliary::{AuxConfig, AuxiliaryInfo};
pub use disk::{build as build_index, resume as resume_index};
pub use documents::Documents;
pub use run::{QueryError, QueryRequest, QueryResult, QueryStage, QueryTimings};

use crate::{
    Frequencies, Index, Term,
    core::DocId,
    index::{ii::InvertedIndex, loader::BoundShard},
    query::{
        complement::{PreparedComplements, SnapshotId},
        plan::Catalog,
    },
};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufReader},
    path::Path,
    sync::Arc,
};

/// Publish a synced marker in the same directory as its temporary name.
/// No existing name, including a dangling link, can be replaced.
pub(crate) fn publish_new(partial: &Path, path: &Path) -> io::Result<()> {
    let dir = File::open(path.parent().unwrap_or(Path::new(".")))?;
    dir.sync_all()?;
    fs::hard_link(partial, path)?;
    fs::remove_file(partial)?;
    dir.sync_all()
}

/// Counts describe the whole snapshot, even for queries resolving a single term.
#[derive(Clone)]
pub struct CorpusInfo {
    pub wiki: String,
    pub documents: usize,
    pub title_terms: usize,
    pub content_terms: usize,
    pub auxiliary: AuxiliaryInfo,
}

pub struct Corpus {
    documents: Arc<Documents>,
    title: FieldIndex,
    content: FieldIndex,
    info: CorpusInfo,
    snapshot: SnapshotId,
    auxiliary: Option<PreparedComplements>,
}

impl Corpus {
    /// Open for reading and prepare any requested complements before returning.
    /// Pass `&AuxConfig::default()` to disable complement preparation.
    pub async fn open(path: impl AsRef<Path>, auxiliary: &AuxConfig) -> io::Result<Self> {
        let path = path.as_ref();
        let mut corpus = if path.is_dir() {
            disk::open(path).await?
        } else {
            Self::from_index(Index::from_jsonl(BufReader::new(File::open(path)?))?)?
        };
        corpus.prepare_auxiliary(auxiliary).await?;
        Ok(corpus)
    }

    /// Use one set of RAM documents for classic search and Boolean queries.
    /// Keep ingestion order for classic score ties. Boolean postings use DocId order.
    pub fn from_index(index: Index) -> io::Result<Self> {
        let mut positions = HashMap::with_capacity(index.len());
        for (position, doc) in index.documents.iter().enumerate() {
            let id = DocId::new(doc.id).ok_or_else(|| io::Error::other("zero document ID"))?;
            if positions.insert(id, position).is_some() {
                return Err(io::Error::other(format!("duplicate document ID {id}")));
            }
        }
        // Classic search and Boolean loads share one analysis of each document.
        let title = FieldIndex::memory(&index, |counts| counts.title > 0);
        let content = FieldIndex::memory(&index, |counts| counts.content > 0);
        let info = CorpusInfo {
            wiki: if index
                .documents
                .first()
                .is_some_and(|doc| doc.url.starts_with("https://en.wikipedia.org/"))
            {
                "enwiki".into()
            } else {
                "simplewiki".into()
            },
            documents: index.len(),
            title_terms: title.len(),
            content_terms: content.len(),
            auxiliary: Default::default(),
        };
        Ok(Self {
            documents: Arc::new(Documents::memory(index, positions)),
            title: FieldIndex::Memory(title),
            content: FieldIndex::Memory(content),
            info,
            snapshot: Default::default(),
            auxiliary: None,
        })
    }

    pub fn info(&self) -> &CorpusInfo {
        &self.info
    }

    pub fn documents(&self) -> Arc<Documents> {
        Arc::clone(&self.documents)
    }

    // Borrow resident fields directly. Bind only requested disk terms into
    // caller-owned maps so the catalog and its cursors can borrow them.
    fn catalog<'a, 'q>(
        &'a self,
        [title, content]: &'a mut [InvertedIndex<'static>; 2],
        loads: impl Iterator<Item = (&'q str, &'q Term)> + Clone,
    ) -> io::Result<Catalog<'a>> {
        let mut catalog = Catalog::for_snapshot(self.snapshot);
        for (name, field, local) in [
            ("title", &self.title, title),
            ("content", &self.content, content),
        ] {
            match field {
                FieldIndex::Memory(index) => catalog.insert(name, index),
                FieldIndex::Disk(shards) => {
                    for (requested, term) in loads.clone() {
                        if name != requested || local.contains_key(term) {
                            continue;
                        }
                        for shard in shards {
                            if let Some(source) = shard.get(term)?
                                && local.insert(term.clone(), source).is_some()
                            {
                                return Err(io::Error::other("duplicate term across shards"));
                            }
                        }
                    }
                    catalog.insert(name, local);
                }
            }
        }
        Ok(catalog)
    }
}

enum FieldIndex {
    Memory(InvertedIndex<'static>),
    Disk(Vec<BoundShard>),
}

impl FieldIndex {
    fn memory(index: &Index, present: impl Fn(&Frequencies) -> bool) -> InvertedIndex<'static> {
        let mut field = InvertedIndex::default();
        for (term, postings) in &index.postings {
            let mut ids: Vec<_> = postings
                .iter()
                .filter(|(_, counts)| present(counts))
                .map(|(position, _)| {
                    DocId::new(index.documents[*position].id).expect("validated ID")
                })
                .collect();
            if !ids.is_empty() {
                ids.sort_unstable();
                field.insert(term.clone(), Box::new(ids.into_boxed_slice()));
            }
        }
        field
    }
}
