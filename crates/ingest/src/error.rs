//! Errors that stop a runner.

use bt_chain::ChainError;
use bt_store::StoreError;

/// Why a runner stopped.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// A node call failed.
    #[error(transparent)]
    Chain(#[from] ChainError),
    /// A database call failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}
