//! Runs the indexing jobs: the head tracker, the sequential live loop, and a run over a range.

mod error;
mod head;
mod job;
mod jobs;
mod live;
mod runner;

pub use error::RunnerError;
pub use head::{learn_specs, load_specs, track_head};
pub use job::{Job, ToWriter};
pub use jobs::PricesJob;
pub use live::run_live;
pub use runner::run_range;
