//! The finalized head.

use crate::{BlockNumber, BlockState, Timestamp};

/// The newest finalized block and its time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head {
    /// The block number.
    pub number: BlockNumber,
    /// The block's time, from `Timestamp.Now`.
    pub ts: Timestamp,
}

impl From<BlockState> for Head {
    fn from(state: BlockState) -> Head {
        Head {
            number: state.at.number,
            ts: state.ts,
        }
    }
}
