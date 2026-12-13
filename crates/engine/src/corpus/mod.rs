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
    Index, Term,
    core::DocId,
    index::{
        block::PostingBlockHandle,
        cursor::{BlockCursor, Cursor},
        dyn_source::DynPostingSource,
        ii::{InvertedIndex, PostingList, PostingSource},
        loader::BoundShard,
    },
    query::{
        Node, QueryDag,
        complement::{PreparedComplements, SnapshotId},
    },
    tokenizer,
};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, BufReader},
    path::Path,
    pin::Pin,
    sync::Arc,
};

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
        let mut titles = HashMap::<Term, Vec<DocId>>::new();
        let mut contents = HashMap::<Term, Vec<DocId>>::new();
        for (position, doc) in index.documents.iter().enumerate() {
            let id = DocId::new(doc.id).ok_or_else(|| io::Error::other("zero document ID"))?;
            if positions.insert(id, position).is_some() {
                return Err(io::Error::other(format!("duplicate document ID {id}")));
            }
            for (text, postings) in [(&doc.title, &mut titles), (&doc.text, &mut contents)] {
                let tokens: HashSet<_> = tokenizer::tokenize(text).collect();
                for term in tokens {
                    postings.entry(term).or_default().push(id);
                }
            }
        }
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
            title_terms: titles.len(),
            content_terms: contents.len(),
            auxiliary: Default::default(),
        };
        Ok(Self {
            documents: Arc::new(Documents::memory(index, positions)),
            title: FieldIndex::memory(titles),
            content: FieldIndex::memory(contents),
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
}

struct MemoryList(Arc<[DocId]>);

impl DynPostingSource for MemoryList {
    type D = DocId;
    fn cursor(&self) -> Pin<Box<dyn Cursor<D = DocId> + '_>> {
        Box::pin(BlockCursor::new(PostingBlockHandle::into_iter(
            self.0.clone(),
        )))
    }
    fn num_docs(&self) -> u64 {
        self.0.len() as u64
    }
    fn num_blocks(&self) -> u64 {
        u64::from(!self.0.is_empty())
    }
}

enum FieldIndex {
    Memory(InvertedIndex<'static, Term>),
    Disk(Vec<BoundShard>),
}

impl FieldIndex {
    fn memory(postings: HashMap<Term, Vec<DocId>>) -> Self {
        let mut index = InvertedIndex::default();
        for (term, mut ids) in postings {
            ids.sort_unstable();
            index.insert(PostingList::new(
                term,
                PostingSource::DocId(Box::new(MemoryList(ids.into()))),
            ));
        }
        Self::Memory(index)
    }

    // Only bind postings mentioned in the DAG. RAM fields already have an index.
    fn resolve(
        &self,
        query: &QueryDag,
        field_name: &str,
    ) -> io::Result<InvertedIndex<'static, Term>> {
        let mut index = InvertedIndex::default();
        if let Self::Disk(shards) = self {
            for node in query.nodes() {
                if let Node::Load { field, term, .. } = node {
                    if field.as_str() != field_name || index.get(term.as_str()).is_some() {
                        continue;
                    }
                    for shard in shards {
                        if let Some(posting) = shard.get(term)?
                            && index.insert(posting).is_some()
                        {
                            return Err(io::Error::other("duplicate term across shards"));
                        }
                    }
                }
            }
        }
        Ok(index)
    }

    fn index<'a>(
        &'a self,
        resolved: &'a InvertedIndex<'static, Term>,
    ) -> &'a InvertedIndex<'static, Term> {
        match self {
            Self::Memory(index) => index,
            Self::Disk(_) => resolved,
        }
    }
}
