//! Runs the indexing jobs: the head tracker, and each job's read stage and writer.

mod error;
mod gap;
mod head;
mod job;
mod jobs;
mod read;
mod runner;
mod runtimes;
mod settings;
mod supervisor;
mod writer;

pub use error::{RunnerError, Task, TaskFailed};
pub use gap::GAP_CHECK_INTERVAL;
pub use head::HEAD_POLL_INTERVAL;
pub use job::{Job, ToWriter};
pub use jobs::{BasketsJob, EpochsJob, IdentitiesJob, PricesJob, ValidatorsJob, basket_floor};
pub use read::{ReadPlan, read_stage};
pub use runner::{Kept, StartError, open_checkpoint, run_range};
pub use runtimes::load_specs;
pub use settings::{
    BatchSettings, DEFAULT_CHANNEL_CAPACITY, DEFAULT_COMMIT_RETRY_FOR, JobModes, JobSettings,
    ModeSettings, commit_policy,
};
pub use supervisor::{DEFAULT_SHUTDOWN_TIMEOUT, RunnerDeps, Stopped, Supervisor};
pub use writer::{CommitRetry, write_stage};
