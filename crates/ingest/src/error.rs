//! Errors that stop a runner.

use bt_chain::{ChainError, SpecsError};
use bt_domain::{BlockNumber, Disposition, HasDisposition};
use bt_store::StoreError;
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
    #[error("a task panicked")]
    TaskPanicked(#[source] JoinError),
}

impl HasDisposition for RunnerError {
    fn disposition(&self) -> Disposition {
        match self {
            Self::Chain(err) => err.disposition(),
            Self::Store(err) => err.disposition(),
            Self::Specs(_)
            | Self::UpstreamClosed
            | Self::ReadPanicked { .. }
            | Self::TaskPanicked(_) => Disposition::StopProcess,
        }
    }
}

/// Whether `err` is what a cancel of `token` left behind, and not a failure.
///
/// `retry_with_backoff` returns the last error of its call when a cancel ends the wait before the
/// next attempt. A stage that was told to stop has not failed, so it ends with `Ok`.
pub(crate) fn stopped_by_cancel(err: &impl HasDisposition, token: &CancellationToken) -> bool {
    token.is_cancelled() && err.disposition() == Disposition::Retry
}
