//! A sidecar for ranked retrieval of whole articles from a shared v5 document store.
//! No Boolean postings or v1 passage artifacts are opened by the builder.
mod blocks;
mod build;
mod coordinate;
mod date;
mod features;
mod filters;
mod format;
mod merge;
mod model;
mod reader;
mod search;
mod snapshot;
// Reuse the pinned numeric decoder without changing v1's private interface
// or any file covered by its source hashes.
#[allow(
    clippy::duplicate_mod,
    reason = "v1's private tree module and source hashes remain frozen"
)]
#[path = "../ranking/trees.rs"]
mod trees;

pub use blocks::{BlockInfo, BlockWork, SearchAudit};
pub use build::{BuildOptions, BuildReport, build};
pub use coordinate::{Coordinates, Field, POSITION_CAP};
pub use features::{ARTICLE_FEATURES, Candidate, CandidatePool, QUORUM_FEATURES};
pub use filters::{Filters, Scope};
pub use model::ArticleModel;
pub use search::{Hit, Quorum, Ranking, SearchRequest, SearchResult, Stats};
pub use snapshot::{ArticleIndex, Info, Page, Wiki};

use std::io;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
