//! The finalized head.

use crate::{BlockNumber, Timestamp};

/// The newest finalized block and its time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head {
    /// The block number.
    pub number: BlockNumber,
    /// The block's time, from `Timestamp.Now`.
    pub ts: Timestamp,
}
