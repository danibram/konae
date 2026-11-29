//! A fenced, S3-backed history of complete SQLite WAL commits.

mod database;
mod repository;
mod wal;

pub use database::{Database, ExternalCommitGuard};
pub use repository::{
    AppCutBlock, AppCutFile, AppCutPackage, AppCutRef, AppCutReuse, Lease, PreparedAppCut, Recovery,
    Repository,
};
pub use wal::{Segment, WalCursor};
mod writer;
pub use writer::Writer;
