//! Errors that stop a runner.

use bt_chain::{ChainError, SpecsError};
use bt_domain::{BlockNumber, Disposition, HasDisposition};
use bt_store::StoreError;
use std::fmt;
use tokio::task::JoinError;
use tokio_util::sync::CancellationToken;

/// Why a runner stopped.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// A node call failed.
    #[error(transparent)]
    Chain(#[from] ChainError),
    /// A database call failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The spec table rejected a spec, such as one the node reported below the table's last row.
    #[error(transparent)]
    Specs(#[from] SpecsError),
    /// The writer's channel closed with no `ToWriter::End`, so the read stage stopped before the
    /// end of its range.
    #[error("the read stage closed its channel before End")]
    UpstreamClosed,
    /// A block reached the writer of a job that keeps a history before a block its schedule
    /// selects below it. Committing it would leave that block without rows.
    #[error("block {block} reached the writer before block {due}, which the job never read")]
    Skipped {
        /// The block that arrived.
        block: BlockNumber,
        /// The first block after the last one the writer took that the job's schedule selects.
        due: BlockNumber,
    },
    /// The task that read a block panicked.
    #[error("the read of block {block} panicked")]
    ReadPanicked {
        /// The block.
        block: BlockNumber,
        /// The panic, as the task's join error.
        #[source]
        source: JoinError,
    },
    /// A task of the supervisor panicked.
    #[error("the task panicked")]
    TaskPanicked(#[source] JoinError),
}

/// A task of the supervisor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Task {
    /// The head tracker.
    HeadTracker,
    /// The gap check.
    GapCheck,
    /// The task that stores the metadata a read fetched.
    MetadataStore,
    /// The read stage of a job.
    Read {
        /// The job's name.
        job: &'static str,
    },
    /// The writer of a job.
    Write {
        /// The job's name.
        job: &'static str,
    },
}

impl Task {
    /// The task's kind: `head`, `gap_check`, `metadata_store`, `read`, or `write`.
    pub fn kind(self) -> &'static str {
        match self {
            Self::HeadTracker => "head",
            Self::GapCheck => "gap_check",
            Self::MetadataStore => "metadata_store",
            Self::Read { .. } => "read",
            Self::Write { .. } => "write",
        }
    }

    /// The `worker` label of the task's node calls and commits: the job's name, `head` for the
    /// head tracker, or `None` for a task that has no worker.
    pub fn worker(self) -> Option<&'static str> {
        match self {
            Self::HeadTracker => Some("head"),
            Self::GapCheck | Self::MetadataStore => None,
            Self::Read { job } | Self::Write { job } => Some(job),
        }
    }
}

impl fmt::Display for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeadTracker => f.write_str("the head tracker"),
            Self::GapCheck => f.write_str("the gap check"),
            Self::MetadataStore => f.write_str("the metadata store"),
            Self::Read { job } => write!(f, "the read stage of {job}"),
            Self::Write { job } => write!(f, "the writer of {job}"),
        }
    }
}

/// The error that ended a task of the supervisor, with the task.
#[derive(Debug, thiserror::Error)]
#[error("{task} failed")]
pub struct TaskFailed {
    /// The task.
    pub task: Task,
    /// Its error.
    #[source]
    pub error: RunnerError,
}

impl HasDisposition for RunnerError {
    fn disposition(&self) -> Disposition {
        match self {
            Self::Chain(err) => err.disposition(),
            Self::Store(err) => err.disposition(),
            Self::Specs(_)
            | Self::UpstreamClosed
            | Self::Skipped { .. }
            | Self::ReadPanicked { .. }
            | Self::TaskPanicked(_) => Disposition::StopProcess,
        }
    }
}

/// The text of `err` and of each error under it, joined by `: `.
pub(crate) fn error_chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    text
}

/// Whether `err` is what a cancel of `token` left behind, and not a failure.
///
/// `retry_with_backoff` returns the last error of its call when a cancel ends the wait before the
/// next attempt. A stage that was told to stop has not failed, so it ends with `Ok`.
pub(crate) fn stopped_by_cancel(err: &impl HasDisposition, token: &CancellationToken) -> bool {
    token.is_cancelled() && err.disposition() == Disposition::Retry
}
