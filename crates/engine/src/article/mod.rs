//! A sidecar for ranked retrieval of whole articles from a shared v5 document store.
//! No Boolean postings or v1 passage artifacts are opened by the builder.
mod build;
mod coordinate;
mod date;
mod filters;
mod format;
mod merge;
mod reader;
mod search;
mod snapshot;

pub use build::{BuildOptions, BuildReport, build};
pub use coordinate::{Coordinates, Field, POSITION_CAP};
pub use filters::{Filters, Scope};
pub use search::{Hit, Ranking, SearchRequest, SearchResult, Stats};
pub use snapshot::{ArticleIndex, Info, Page, Wiki};

use std::io;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
