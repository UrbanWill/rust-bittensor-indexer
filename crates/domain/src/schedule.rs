//! Which blocks a job reads, and what it keeps of them.

use crate::plan::BLOCK_SECS;
use crate::{BlockNumber, Timestamp};
use std::fmt;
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

    /// The first block after `n` that the job reads. `None` past the last block number.
    pub fn next_after(self, n: BlockNumber) -> Option<BlockNumber> {
        let after = n.next()?;
        match self {
            Self::EveryBlock => Some(after),
            Self::Every(k) => after
                .get()
                .checked_next_multiple_of(k.get())
                .map(BlockNumber::new),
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

    /// The seconds from `now` for which the rows of a commit at block `last` stay the job's
    /// newest, when `last_ts` is the chain time of `last`. The next block the job reads is due
    /// `BLOCK_SECS` after `last_ts` for each block up to it.
    ///
    /// The answer is at least one block time, also when that block is overdue, as it is for a
    /// job that lags. It is at most the time between two blocks the job reads, also when the
    /// clock that gave `now` runs behind the chain.
    pub fn fresh_secs(self, last: BlockNumber, last_ts: Timestamp, now: Timestamp) -> u64 {
        let interval = u64::from(self.interval());
        let past_a_read = u64::from(last.get()).checked_rem(interval).unwrap_or(0);
        let blocks_to_next = interval.saturating_sub(past_a_read);
        let due_in = last_ts
            .0
            .timestamp()
            .saturating_add_unsigned(blocks_to_next.saturating_mul(BLOCK_SECS))
            .saturating_sub(now.0.timestamp());

        u64::try_from(due_in)
            .unwrap_or(0)
            .clamp(BLOCK_SECS, interval.saturating_mul(BLOCK_SECS))
    }
}

const EVERY_100: Schedule = Schedule::Every(NonZeroU32::new(100).unwrap());
const EVERY_500: Schedule = Schedule::Every(NonZeroU32::new(500).unwrap());

/// A job, by the name its rows carry in `checkpoint.worker`, its metrics, and its settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum JobName {
    /// `prices`: the pool of every subnet, at every block.
    Prices,
    /// `validators`: the validator snapshot, every 100 blocks.
    Validators,
    /// `epochs`: the epochs and dividends of every subnet, at every block.
    Epochs,
    /// `baskets`: the root baskets, every 500 blocks, about 100 minutes.
    ///
    /// One `get_all_validator_baskets` call takes up to 34 s and returns about 444 KB, so a
    /// shorter interval costs the node much more and adds little to the root APR: 7 days hold
    /// 100 snapshots, and the first interval of a span, which adds nothing, is under 1% of it.
    Baskets,
    /// `identities`: the subnet identities, every 100 blocks.
    Identities,
}

impl JobName {
    /// Every job, in the order `ingest` starts them.
    pub const ALL: [JobName; 5] = [
        Self::Prices,
        Self::Validators,
        Self::Epochs,
        Self::Baskets,
        Self::Identities,
    ];

    /// The job's name, such as `prices`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prices => "prices",
            Self::Validators => "validators",
            Self::Epochs => "epochs",
            Self::Baskets => "baskets",
            Self::Identities => "identities",
        }
    }

    /// The blocks the job reads.
    pub const fn schedule(self) -> Schedule {
        match self {
            Self::Prices | Self::Epochs => Schedule::EveryBlock,
            Self::Validators | Self::Identities => EVERY_100,
            Self::Baskets => EVERY_500,
        }
    }

    /// The job named `worker`. `None` for a name no job has, such as a test's.
    pub fn of(worker: &str) -> Option<JobName> {
        Self::ALL.into_iter().find(|job| job.as_str() == worker)
    }
}

impl fmt::Display for JobName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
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
    use chrono::DateTime;

    fn every(k: u32) -> Schedule {
        Schedule::Every(NonZeroU32::new(k).unwrap())
    }

    #[test]
    fn the_interval_is_the_distance_between_two_scheduled_blocks() {
        let intervals: Vec<_> = JobName::ALL
            .into_iter()
            .map(|job| (job.as_str(), job.schedule().interval()))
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

    /// `secs` seconds after an arbitrary chain time.
    fn at(secs: i64) -> Timestamp {
        Timestamp(DateTime::from_timestamp(1_762_963_200_i64.saturating_add(secs), 0).unwrap())
    }

    #[test]
    fn a_commit_stays_fresh_until_the_next_block_the_job_reads_is_due() {
        let committed = BlockNumber::new(9_491_300);
        let fresh = |now| every(100).fresh_secs(committed, at(0), at(now));

        assert_eq!(fresh(0), 1_200);
        assert_eq!(fresh(100), 1_100);
        assert_eq!(fresh(1_188), 12);
    }

    #[test]
    fn a_commit_whose_next_block_is_overdue_stays_fresh_for_one_block_time() {
        let committed = BlockNumber::new(9_491_300);

        assert_eq!(every(100).fresh_secs(committed, at(0), at(1_195)), 12);
        assert_eq!(every(100).fresh_secs(committed, at(0), at(1_200)), 12);
        assert_eq!(every(100).fresh_secs(committed, at(0), at(86_400)), 12);
    }

    #[test]
    fn a_commit_of_an_every_block_job_stays_fresh_for_one_block_time() {
        let committed = BlockNumber::new(9_491_345);

        for now in [-30, 0, 5, 12, 40, 86_400] {
            let fresh = Schedule::EveryBlock.fresh_secs(committed, at(0), at(now));
            assert_eq!(fresh, 12, "{now}");
        }
    }

    #[test]
    fn a_commit_between_two_scheduled_blocks_stays_fresh_until_the_next_one() {
        let moved_back_to = BlockNumber::new(9_491_345);

        let fresh = every(100).fresh_secs(moved_back_to, at(0), at(0));

        assert_eq!(fresh, 55 * 12);
    }

    #[test]
    fn a_clock_behind_the_chain_does_not_stretch_the_freshness_past_the_interval() {
        let committed = BlockNumber::new(9_491_300);

        assert_eq!(every(100).fresh_secs(committed, at(0), at(-3_600)), 1_200);
        assert_eq!(every(500).fresh_secs(committed, at(0), at(-3_600)), 6_000);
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
    fn next_after_is_the_first_selected_block_past_n() {
        let next = |schedule: Schedule, n| {
            schedule
                .next_after(BlockNumber::new(n))
                .map(BlockNumber::get)
        };

        assert_eq!(next(Schedule::EveryBlock, 9_491_345), Some(9_491_346));
        assert_eq!(next(every(100), 9_491_300), Some(9_491_400));
        assert_eq!(next(every(100), 9_491_345), Some(9_491_400));
        assert_eq!(next(every(500), 9_490_999), Some(9_491_000));
        assert_eq!(next(every(100), u32::MAX - 1), None);
        assert_eq!(next(Schedule::EveryBlock, u32::MAX), None);
    }

    #[test]
    fn a_job_is_found_by_its_name_and_no_other() {
        for job in JobName::ALL {
            assert_eq!(JobName::of(job.as_str()), Some(job));
            assert_eq!(job.to_string(), job.as_str());
        }
        assert_eq!(JobName::of("newer-job"), None);
        assert_eq!(JobName::of("Prices"), None);
    }

    #[test]
    fn every_job_has_its_own_name() {
        let names: Vec<&str> = JobName::ALL.into_iter().map(JobName::as_str).collect();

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
