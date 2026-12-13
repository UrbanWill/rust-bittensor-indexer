//! Runs the indexing jobs: the head tracker, and each job's read stage and writer.

mod error;
mod gap;
mod head;
mod job;
mod jobs;
mod read;
mod runner;
mod supervisor;
mod writer;

pub use error::{RunnerError, Task, TaskFailed};
pub use gap::GAP_CHECK_INTERVAL;
pub use head::{HEAD_POLL_INTERVAL, load_specs};
pub use job::{Job, ToWriter};
pub use jobs::{BasketsJob, EpochsJob, IdentitiesJob, PricesJob, ValidatorsJob, basket_floor};
pub use read::{ReadPlan, read_stage, spawn_read};
pub use runner::{
    DEFAULT_CHANNEL_CAPACITY, JobModes, Kept, ModeSettings, StartError, open_checkpoint, run_range,
};
pub use supervisor::{DEFAULT_SHUTDOWN_TIMEOUT, RunnerDeps, Stopped, Supervisor};
pub use writer::{
    BatchSettings, CommitRetry, DEFAULT_COMMIT_RETRY_FOR, commit_policy, write_stage,
};
