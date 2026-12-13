//! Optional, explicitly prepared complements for an immutable live-doc snapshot.
//! No query builds these automatically. The byte cap covers retained DocId arrays
//! (including the universe), not allocator metadata or a hard process RSS limit.
use super::{DocumentField, budget::ExecutionOptions, plan::Catalog};
use crate::{
    Term,
    core::DocId,
    index::{
        block::{AdvanceDoc, PostingBlockHandle},
        cursor::{BlockCursor, Cursor, CursorExt},
        dyn_source::DynPostingSource,
        ii::PostingKind,
    },
};
use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

pub struct ComplementOptions {
    pub max_bytes: usize,
    pub max_terms: usize,
    pub min_document_frequency: f64,
    pub execution: ExecutionOptions,
}
impl Default for ComplementOptions {
    fn default() -> Self {
        Self {
            max_bytes: 16 * 1024 * 1024,
            max_terms: 32,
            min_document_frequency: 0.9,
            execution: ExecutionOptions::default(),
        }
    }
}
#[derive(Clone, Debug, Default)]
pub struct ComplementReport {
    pub terms_built: usize,
    pub terms_skipped: usize,
    pub retained_bytes: usize,
    pub build_ms: f64,
}
pub(super) struct Docs(pub Box<[DocId]>);
impl DynPostingSource for Docs {
    type D = DocId;
    fn num_docs(&self) -> u64 {
        self.0.len() as u64
    }
    fn num_blocks(&self) -> u64 {
        u64::from(!self.0.is_empty())
    }
    fn cursor(&self) -> Pin<Box<dyn Cursor<D = DocId> + '_>> {
        Box::pin(BlockCursor::new(PostingBlockHandle::into_iter(
            self.0.as_ref(),
        )))
    }
}
/// Identity of one immutable application index/live-document snapshot. Generate
/// a new ID after any additions, deletions, field replacement, or index reload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotId(u64);
impl SnapshotId {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}
impl Default for SnapshotId {
    fn default() -> Self {
        Self::new()
    }
}
/// Cheaply shared, immutable prepared lists. This contains no file/runtime handles.
#[derive(Clone)]
pub struct PreparedComplements {
    snapshot: SnapshotId,
    cache: Arc<ComplementCache>,
}
impl PreparedComplements {
    pub fn report(&self) -> &ComplementReport {
        &self.cache.report
    }
    pub fn terms(&self) -> impl Iterator<Item = (&DocumentField, &Term)> {
        self.cache.entries.keys().map(|(field, term)| (field, term))
    }
}
pub(super) struct ComplementCache {
    pub live: Docs,
    pub entries: HashMap<(DocumentField, Term), Docs>,
    pub report: ComplementReport,
}
impl<'index> Catalog<'index> {
    /// Prepare selected common terms against an explicit, strictly sorted set of
    /// LIVE DocIds. This also restricts every query result to that live universe,
    /// making deletions and fields with out-of-snapshot postings unambiguous.
    ///
    /// The borrowed index snapshot and live universe cannot change while a plan
    /// uses the catalog. Replacing a catalog field invalidates this entire cache;
    /// prepare again with the new live universe after additions/deletions.
    /// On error, the previous snapshot/cache remains usable. No files are written.
    pub async fn prepare_complements(
        &mut self,
        live_docs: Vec<DocId>,
        terms: impl IntoIterator<Item = (DocumentField, Term)>,
        options: ComplementOptions,
    ) -> io::Result<ComplementReport> {
        if !options.min_document_frequency.is_finite()
            || !(0.0..=1.0).contains(&options.min_document_frequency)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "complement frequency must be in [0,1]",
            ));
        }
        let started = Instant::now();
        let mut work = 0u64;
        let check = |work: u64| -> io::Result<()> {
            if options.execution.cancellation.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "complement preparation cancelled",
                ));
            }
            if started.elapsed() >= options.execution.timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "complement preparation deadline exceeded",
                ));
            }
            if work > options.execution.max_work {
                return Err(io::Error::other(
                    "complement preparation work budget exceeded",
                ));
            }
            Ok(())
        };
        for (i, chunk) in live_docs.chunks(4096).enumerate() {
            check(i as u64 * 4096)?;
            if chunk.windows(2).any(|w| w[0] >= w[1])
                || (i > 0 && live_docs[i * 4096 - 1] >= chunk[0])
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "live document IDs must be strictly sorted and unique",
                ));
            }
        }
        let bytes = live_docs
            .len()
            .checked_mul(size_of::<DocId>())
            .ok_or_else(|| io::Error::other("universe byte count overflow"))?;
        if bytes > options.max_bytes {
            return Err(io::Error::other(
                "live universe exceeds complement byte budget",
            ));
        }
        work += live_docs.len() as u64;
        check(work)?;
        let mut cache = ComplementCache {
            live: Docs(live_docs.into_boxed_slice()),
            entries: HashMap::new(),
            report: ComplementReport {
                retained_bytes: bytes,
                ..ComplementReport::default()
            },
        };
        let mut probes: Vec<Option<AdvanceDoc<DocId>>> = (0..256).map(|_| None).collect();
        for (field, term) in terms.into_iter().take(options.max_terms) {
            check(work)?;
            let term = crate::tokenizer::query_term(&term)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            if cache.entries.contains_key(&(field.clone(), term.clone())) {
                continue;
            }
            let index = self.fields.get(&field).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "unknown complement field")
            })?;
            let Some(list) = index.get(term.as_str()) else {
                cache.report.terms_skipped += 1;
                continue;
            };
            if cache.live.0.is_empty()
                || list.metadata().num_docs as f64 / (cache.live.0.len() as f64)
                    < options.min_document_frequency
            {
                cache.report.terms_skipped += 1;
                continue;
            }
            let crate::index::ii::PostingSource::DocId(source) =
                list.source(PostingKind::DocId).unwrap();
            let mut cursor = source.cursor();
            let slots = (options.max_bytes - cache.report.retained_bytes) / size_of::<DocId>();
            let mut inverse = Vec::new();
            let mut overflow = false;
            for targets in cache.live.0.chunks(256) {
                check(work)?;
                let mut done = 0;
                while done < targets.len() {
                    let n = cursor
                        .advance_batch(&targets[done..], &mut probes[done..targets.len()])
                        .await?;
                    if n == 0 {
                        return Err(io::Error::other("complement probe made no progress"));
                    }
                    work += n as u64;
                    check(work)?;
                    done += n;
                }
                for (&id, probe) in targets.iter().zip(probes.iter_mut()) {
                    if !matches!(probe.take().unwrap(), AdvanceDoc::Found(_)) {
                        if inverse.len() == slots {
                            overflow = true;
                            break;
                        }
                        if inverse.len() == inverse.capacity() {
                            inverse.reserve_exact(
                                inverse.capacity().max(256).min(slots - inverse.len()),
                            );
                        }
                        inverse.push(id);
                    }
                }
                if overflow {
                    break;
                }
                // Explicit preparation is async and must also be cooperative for
                // RAM-backed sources. poll_fn yields exactly once per chunk.
                let mut yielded = false;
                std::future::poll_fn(|cx| {
                    if yielded {
                        std::task::Poll::Ready(())
                    } else {
                        yielded = true;
                        cx.waker().wake_by_ref();
                        std::task::Poll::Pending
                    }
                })
                .await;
            }
            let frequency = 1.0 - inverse.len() as f64 / cache.live.0.len() as f64;
            if overflow || frequency < options.min_document_frequency {
                cache.report.terms_skipped += 1;
                continue;
            }
            cache.report.retained_bytes += inverse.len() * size_of::<DocId>();
            cache.report.terms_built += 1;
            cache
                .entries
                .insert((field, term), Docs(inverse.into_boxed_slice()));
        }
        check(work)?;
        cache.report.build_ms = started.elapsed().as_secs_f64() * 1000.0;
        let report = cache.report.clone();
        self.complements = Some(Arc::new(cache));
        Ok(report)
    }
    /// Export for query catalogs belonging to the SAME immutable snapshot.
    pub fn prepared_complements(&self) -> Option<PreparedComplements> {
        self.complements.as_ref().map(|cache| PreparedComplements {
            snapshot: self.snapshot,
            cache: cache.clone(),
        })
    }
    /// Create query-specific field views of a snapshot. The application must
    /// keep the underlying field indexes and live universe immutable for this ID.
    pub fn for_snapshot(snapshot: SnapshotId) -> Self {
        Self {
            fields: HashMap::new(),
            complements: None,
            snapshot,
        }
    }
    /// Install only after registering this query's fields. Field replacement
    /// afterward invalidates the cache and advances the catalog identity.
    pub fn use_prepared_complements(&mut self, prepared: &PreparedComplements) -> io::Result<()> {
        if self.snapshot != prepared.snapshot {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "prepared auxiliary lists belong to a different index snapshot",
            ));
        }
        self.complements = Some(prepared.cache.clone());
        Ok(())
    }
    pub fn complement_report(&self) -> Option<&ComplementReport> {
        self.complements.as_ref().map(|c| &c.report)
    }
}
