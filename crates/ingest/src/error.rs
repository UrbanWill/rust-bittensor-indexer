//! Errors that stop a runner.

use bt_chain::{ChainError, SpecsError};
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
    /// The spec table rejected a spec, such as one the node reported below the table's last row.
    #[error(transparent)]
    Specs(#[from] SpecsError),
}
