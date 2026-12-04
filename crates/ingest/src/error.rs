//! Errors that stop a runner.

use bt_chain::{ChainError, SpecsError};
use bt_domain::BlockNumber;
use bt_store::StoreError;
use tokio::task::JoinError;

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
