//! Which blocks a job reads, and how far back it starts.

use crate::BlockNumber;
use std::num::NonZeroU32;
use std::time::Duration;

/// The blocks a job reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schedule {
    /// Every block.
    EveryBlock,
    /// Every block whose number is a multiple of `k`.
    Every(NonZeroU32),
}

impl Schedule {
    /// Whether the job reads block `n`.
    pub fn selects(self, n: BlockNumber) -> bool {
        match self {
            Self::EveryBlock => true,
            Self::Every(k) => n.get().is_multiple_of(k.get()),
        }
    }
}

/// Where a job starts on its first run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// From the first dTAO block.
    Full,
    /// The last stretch of chain time this long.
    Window(Duration),
    /// Only the newest scheduled block. The job never backfills.
    Latest,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every(k: u32) -> Schedule {
        Schedule::Every(NonZeroU32::new(k).unwrap())
    }

    #[test]
    fn every_block_selects_each_block() {
        for n in [0, 1, 4_920_350, u32::MAX] {
            assert!(Schedule::EveryBlock.selects(BlockNumber::new(n)), "{n}");
        }
    }

    #[test]
    fn every_k_selects_the_multiples_of_k() {
        let selected: Vec<u32> = (9_491_298..=9_491_402)
            .filter(|&n| every(100).selects(BlockNumber::new(n)))
            .collect();

        assert_eq!(selected, [9_491_300, 9_491_400]);
        assert!(every(2).selects(BlockNumber::new(0)));
        assert!(!every(2).selects(BlockNumber::new(u32::MAX)));
        assert!(every(1).selects(BlockNumber::new(u32::MAX)));
    }
}
