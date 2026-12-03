//! Runs the indexing jobs: the head tracker today, the job runners next.

mod error;
mod head;

pub use error::RunnerError;
pub use head::track_head;
