//! Runs the indexing jobs: the head tracker and the sequential live loop.

mod error;
mod head;
mod job;
mod jobs;
mod live;

pub use error::RunnerError;
pub use head::{learn_specs, load_specs, track_head};
pub use job::Job;
pub use jobs::PricesJob;
pub use live::run_live;
