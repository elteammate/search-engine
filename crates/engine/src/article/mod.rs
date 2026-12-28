//! A sidecar for ranked retrieval of whole articles from a shared v5 document store.
//! No Boolean postings or v1 passage artifacts are opened by the builder.
mod blocks;
mod boolean_gate;
mod boolean_native;
mod build;
mod coordinate;
mod date;
mod features;
mod filters;
mod format;
mod inspection;
mod merge;
mod model;
mod reader;
mod search;
mod session;
mod session_category;
mod snapshot;
mod snippets;

pub use blocks::{BlockInfo, BlockWork, SearchAudit};
pub use boolean_gate::{BOOLEAN_FEATURES, BooleanClause, BooleanInspection};
pub use boolean_native::{NativeClause, NativeLiteral};
pub use build::{BuildOptions, BuildReport, build};
pub use coordinate::{Coordinates, Field, POSITION_CAP};
pub use features::{ARTICLE_FEATURES, Candidate, CandidatePool, QUORUM_FEATURES};
pub use filters::{Filters, Scope};
pub use inspection::{
    CandidateInspection, FeatureVector, GateEvaluation, InspectedSearch, Inspection,
    QuorumInspection, Stage, TermInspection,
};
pub use model::ArticleModel;
pub use search::{Hit, Quorum, Ranking, SearchRequest, SearchResult, Stats};
pub use session::{
    PriorClick, PriorQuery, SessionHistory, SessionInspection, SessionModel, SessionSummary,
};
pub use snapshot::{ArticleIndex, Info, Page, Wiki};
pub use snippets::{Snippet, SnippetMode};

use std::io;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
