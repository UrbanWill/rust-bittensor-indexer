//! Where each job is.

use crate::{BlockNumber, Timestamp};
use std::fmt;
use std::str::FromStr;

/// Whether a job is catching up to the head or following it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Reading old blocks in large batches.
    Backfill,
    /// Following the head one block at a time.
    Live,
}

impl Mode {
    /// The name in the `checkpoint.mode` column, `backfill` or `live`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backfill => "backfill",
            Self::Live => "live",
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Text that names no mode.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("mode {0:?} is not backfill or live")]
pub struct UnknownMode(pub String);

impl FromStr for Mode {
    type Err = UnknownMode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        [Self::Backfill, Self::Live]
            .into_iter()
            .find(|mode| mode.as_str() == s)
            .ok_or_else(|| UnknownMode(s.to_owned()))
    }
}

/// A job's `checkpoint` row.
#[derive(Clone, Debug, PartialEq)]
pub struct Checkpoint {
    /// The job's name, such as `prices`.
    pub worker: String,
    /// The job's mode.
    pub mode: Mode,
    /// Where the job's history starts, fixed on its first run.
    pub start_block: BlockNumber,
    /// The last block committed.
    pub last_block: BlockNumber,
    /// The chain time of `last_block`. The Unix epoch before the first commit.
    pub last_block_ts: Timestamp,
    /// The finalized head when `last_block` was committed.
    pub target_block: BlockNumber,
    /// Blocks of chain covered per second.
    pub blocks_per_sec: f32,
    /// When the last commit happened.
    pub updated_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_round_trips_through_its_column_name() {
        for (mode, name) in [(Mode::Backfill, "backfill"), (Mode::Live, "live")] {
            assert_eq!(mode.as_str(), name);
            assert_eq!(mode.to_string(), name);
            assert_eq!(name.parse(), Ok(mode));
        }
    }

    #[test]
    fn rejects_a_mode_it_does_not_know() {
        for s in ["", "Live", "LIVE", " live", "paused"] {
            assert_eq!(s.parse::<Mode>(), Err(UnknownMode(s.to_owned())), "{s:?}");
        }
    }
}
