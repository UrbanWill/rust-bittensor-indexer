//! Which blocks a job reads, and what it keeps of them.

use crate::BlockNumber;
use std::num::NonZeroU32;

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

    /// The blocks from one block the job reads to the next: 1 for every block, and `k` for
    /// every `k`-th block.
    pub fn interval(self) -> u32 {
        match self {
            Self::EveryBlock => 1,
            Self::Every(k) => k.get(),
        }
    }
}

/// The `prices` job: every block.
pub const PRICES: (&str, Schedule) = ("prices", Schedule::EveryBlock);

/// The `validators` job: every block whose number is a multiple of 100.
pub const VALIDATORS: (&str, Schedule) =
    ("validators", Schedule::Every(NonZeroU32::new(100).unwrap()));

/// The `epochs` job: every block.
pub const EPOCHS: (&str, Schedule) = ("epochs", Schedule::EveryBlock);

/// The `baskets` job: every block whose number is a multiple of 500.
pub const BASKETS: (&str, Schedule) = ("baskets", Schedule::Every(NonZeroU32::new(500).unwrap()));

/// The `identities` job: every block whose number is a multiple of 100.
pub const IDENTITIES: (&str, Schedule) =
    ("identities", Schedule::Every(NonZeroU32::new(100).unwrap()));

/// Every job's name and schedule.
pub fn schedules() -> Vec<(&'static str, Schedule)> {
    vec![PRICES, VALIDATORS, EPOCHS, BASKETS, IDENTITIES]
}

/// The schedule of the job named `worker`. `None` for a name the table lacks.
pub fn schedule_of(worker: &str) -> Option<Schedule> {
    schedules()
        .into_iter()
        .find_map(|(name, schedule)| (name == worker).then_some(schedule))
}

/// The newest block at or below `head` that `schedule` selects.
pub fn newest_scheduled(schedule: Schedule, head: BlockNumber) -> BlockNumber {
    match schedule {
        Schedule::EveryBlock => head,
        Schedule::Every(k) => BlockNumber::new(head.get().saturating_sub(head.get() % k)),
    }
}

/// What a job's tables hold of the blocks it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keeps {
    /// Rows for each block. The job reads every scheduled block after its checkpoint.
    History,
    /// The newest snapshot alone. The job reads the newest scheduled block and skips the ones
    /// it missed, so it never backfills.
    Snapshot,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every(k: u32) -> Schedule {
        Schedule::Every(NonZeroU32::new(k).unwrap())
    }

    #[test]
    fn the_interval_is_the_distance_between_two_scheduled_blocks() {
        let intervals: Vec<_> = schedules()
            .into_iter()
            .map(|(name, schedule)| (name, schedule.interval()))
            .collect();

        assert_eq!(
            intervals,
            [
                ("prices", 1),
                ("validators", 100),
                ("epochs", 1),
                ("baskets", 500),
                ("identities", 100)
            ]
        );
    }

    #[test]
    fn every_block_selects_each_block() {
        for n in [0, 1, 4_920_350, u32::MAX] {
            assert!(Schedule::EveryBlock.selects(BlockNumber::new(n)), "{n}");
        }
    }

    #[test]
    fn newest_scheduled_is_the_head_for_an_every_block_job() {
        let head = BlockNumber::new(9_491_345);

        assert_eq!(newest_scheduled(Schedule::EveryBlock, head), head);
    }

    #[test]
    fn newest_scheduled_rounds_down_to_a_multiple_of_k() {
        let at = |k, head| newest_scheduled(every(k), BlockNumber::new(head)).get();

        assert_eq!(at(100, 9_491_345), 9_491_300);
        assert_eq!(at(100, 9_491_400), 9_491_400);
        assert_eq!(at(500, 9_491_345), 9_491_000);
        assert_eq!(at(100, 99), 0);
        assert_eq!(at(1, 9_491_345), 9_491_345);
        assert_eq!(at(100, u32::MAX), 4_294_967_200);
    }

    #[test]
    fn newest_scheduled_is_always_selected() {
        for head in [0, 1, 99, 100, 9_491_345, u32::MAX] {
            let head = BlockNumber::new(head);
            for schedule in [Schedule::EveryBlock, every(100), every(500)] {
                assert!(schedule.selects(newest_scheduled(schedule, head)));
            }
        }
    }

    #[test]
    fn schedule_of_finds_a_job_by_its_worker_name() {
        assert_eq!(schedule_of("prices"), Some(Schedule::EveryBlock));
        assert_eq!(schedule_of("validators"), Some(every(100)));
        assert_eq!(schedule_of("epochs"), Some(Schedule::EveryBlock));
        assert_eq!(schedule_of("baskets"), Some(every(500)));
        assert_eq!(schedule_of("identities"), Some(every(100)));
        assert_eq!(schedule_of("newer-job"), None);
    }

    #[test]
    fn schedules_name_each_job_once() {
        let names: Vec<&str> = schedules().into_iter().map(|(name, _)| name).collect();

        assert_eq!(
            names,
            ["prices", "validators", "epochs", "baskets", "identities"]
        );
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
