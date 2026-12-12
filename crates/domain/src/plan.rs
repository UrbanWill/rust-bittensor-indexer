//! Which blocks a job reads next, which mode it is in, and how fast it goes.

use crate::{BlockNumber, Checkpoint, Keeps, Mode, Schedule, newest_scheduled};
use std::ops::RangeInclusive;
use std::time::Duration;

/// The first dTAO block, where a `full` start begins. No job starts below it.
pub const FIRST_DTAO_BLOCK: BlockNumber = BlockNumber::new(4_920_350);

/// The slot time of the chain. A block takes this long or, after a missed slot, longer.
pub(crate) const BLOCK_SECS: u64 = 12;

pub(crate) fn first_scheduled(schedule: Schedule, n: BlockNumber) -> BlockNumber {
    match schedule {
        Schedule::EveryBlock => n,
        Schedule::Every(k) => n
            .get()
            .checked_next_multiple_of(k.get())
            .map_or_else(|| newest_scheduled(schedule, n), BlockNumber::new),
    }
}

/// The blocks the job behind `cp` goes through next, when the finalized head is `head`. The job
/// reads the blocks of the range that `s` selects. `None` when the head is not past the
/// checkpoint.
///
/// A job that keeps a snapshot starts the range at the newest block `s` selects, so it reads
/// that block alone and skips the ones it missed, however long it was stopped. A job that keeps
/// a history continues after its checkpoint.
pub fn next_range(
    cp: &Checkpoint,
    keeps: Keeps,
    s: Schedule,
    head: BlockNumber,
) -> Option<RangeInclusive<BlockNumber>> {
    let after = cp.last_block.next()?;
    let first = match keeps {
        Keeps::Snapshot => after.max(newest_scheduled(s, head)),
        Keeps::History => after,
    };

    (first <= head).then_some(first..=head)
}

impl Mode {
    /// The mode of a job whose last block is `last_block` when the finalized head is `head`.
    ///
    /// The job is behind, and in `Backfill`, while `last_block` is below the newest block
    /// `schedule` selects at or below `head - live_threshold`. Otherwise it is `Live`. So a job
    /// every 100 blocks is not behind when the head reaches its next block, only when that block
    /// is `live_threshold` blocks old and still not its last. The same test switches a job both
    /// ways, so the mode it is in does not change the answer.
    pub fn next(
        self,
        schedule: Schedule,
        last_block: BlockNumber,
        head: BlockNumber,
        live_threshold: u32,
    ) -> Mode {
        let due = BlockNumber::new(head.get().saturating_sub(live_threshold));
        if last_block < newest_scheduled(schedule, due) {
            Mode::Backfill
        } else {
            Mode::Live
        }
    }
}

/// A rate in blocks a second, averaged over about the last `window`.
#[derive(Clone, Copy, Debug)]
pub struct Ewma {
    per_sec: f32,
    window: Duration,
}

impl Ewma {
    /// A rate of 0 that averages over `window`.
    pub fn new(window: Duration) -> Ewma {
        Ewma {
            per_sec: 0.0,
            window,
        }
    }

    /// Counts `blocks` covered in `elapsed`, and returns the new rate.
    ///
    /// From a rate of 0 the blocks set the rate. After that a stretch as long as the window
    /// moves the rate 63% of the way to its own, and a shorter one moves it less. A stretch of
    /// no time leaves the rate as it is.
    pub fn record(&mut self, blocks: u32, elapsed: Duration) -> f32 {
        let secs = elapsed.as_secs_f64();
        if secs > 0.0 {
            let was = f64::from(self.per_sec);
            let weight = if was > 0.0 {
                1.0 - (-secs / self.window.as_secs_f64()).exp()
            } else {
                1.0
            };
            self.per_sec = (was + weight * (f64::from(blocks) / secs - was)) as f32;
        }

        self.per_sec
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Start, Timestamp, progress};
    use std::num::NonZeroU32;

    fn every(k: u32) -> Schedule {
        Schedule::Every(NonZeroU32::new(k).unwrap())
    }

    fn block(n: u32) -> BlockNumber {
        BlockNumber::new(n)
    }

    fn cp(start: u32, last: u32) -> Checkpoint {
        Checkpoint {
            worker: "job".to_owned(),
            mode: Mode::Backfill,
            start_block: block(start),
            start: Some(Start::Head),
            start_block_ts: None,
            last_block: block(last),
            last_block_ts: Timestamp(Default::default()),
            target_block: block(last),
            blocks_per_sec: 0.0,
            updated_at: Timestamp(Default::default()),
        }
    }

    #[test]
    fn percent_done_counts_from_the_start_block() {
        let row = cp(9_260_500, 9_440_000);

        let p = progress(&row, every(500), block(9_491_345));

        assert_eq!(p.lag, 51_000);
        assert_eq!(format!("{:.1}", p.percent_done), "77.9");
    }

    #[test]
    fn a_job_with_a_history_continues_after_its_checkpoint() {
        let row = cp(9_260_462, 9_450_000);
        let head = block(9_491_345);

        assert_eq!(
            next_range(&row, Keeps::History, Schedule::EveryBlock, head),
            Some(block(9_450_001)..=head)
        );
    }

    #[test]
    fn a_snapshot_job_jumps_to_the_newest_scheduled_block() {
        let stopped_long_ago = cp(9_400_000, 9_400_000);
        let head = block(9_491_345);

        let range = next_range(&stopped_long_ago, Keeps::Snapshot, every(100), head).unwrap();

        assert_eq!(range, block(9_491_300)..=head);
        let read: Vec<u32> = (range.start().get()..=range.end().get())
            .filter(|&n| every(100).selects(block(n)))
            .collect();
        assert_eq!(read, [9_491_300]);
    }

    #[test]
    fn a_snapshot_job_reads_nothing_until_the_next_scheduled_block() {
        let row = cp(9_491_300, 9_491_300);

        let between = next_range(&row, Keeps::Snapshot, every(100), block(9_491_345)).unwrap();
        let at_the_next = next_range(&row, Keeps::Snapshot, every(100), block(9_491_400));

        assert!(!(9_491_301..=9_491_345).any(|n| every(100).selects(block(n))));
        assert_eq!(between, block(9_491_301)..=block(9_491_345));
        assert_eq!(at_the_next, Some(block(9_491_400)..=block(9_491_400)));
    }

    #[test]
    fn no_range_until_the_head_passes_the_checkpoint() {
        let row = cp(9_491_300, 9_491_345);

        for keeps in [Keeps::History, Keeps::Snapshot] {
            for head in [9_491_000, 9_491_345] {
                let range = next_range(&row, keeps, Schedule::EveryBlock, block(head));
                assert_eq!(range, None, "{keeps:?} at {head}");
            }
        }
        let at_the_end = cp(0, u32::MAX);
        assert_eq!(
            next_range(
                &at_the_end,
                Keeps::History,
                Schedule::EveryBlock,
                block(u32::MAX)
            ),
            None
        );
    }

    fn mode_at(schedule: Schedule, last: u32, head: u32) -> Mode {
        Mode::Live.next(schedule, block(last), block(head), 20)
    }

    #[test]
    fn a_job_far_below_the_head_is_in_backfill() {
        let epochs = mode_at(Schedule::EveryBlock, 9_450_000, 9_491_345);
        let baskets = mode_at(every(500), 9_440_000, 9_491_345);

        assert_eq!((epochs, baskets), (Mode::Backfill, Mode::Backfill));
    }

    #[test]
    fn a_job_within_the_threshold_of_the_head_is_live() {
        let prices = mode_at(Schedule::EveryBlock, 9_491_343, 9_491_345);
        let validators = mode_at(every(100), 9_491_300, 9_491_345);

        assert_eq!((prices, validators), (Mode::Live, Mode::Live));
        assert_eq!(
            mode_at(Schedule::EveryBlock, 9_491_325, 9_491_345),
            Mode::Live
        );
        assert_eq!(
            mode_at(Schedule::EveryBlock, 9_491_324, 9_491_345),
            Mode::Backfill
        );
    }

    #[test]
    fn a_job_every_100_blocks_stays_live_when_the_head_reaches_its_next_block() {
        for head in [9_491_399, 9_491_400, 9_491_419] {
            assert_eq!(mode_at(every(100), 9_491_300, head), Mode::Live, "{head}");
        }
        assert_eq!(mode_at(every(100), 9_491_300, 9_491_420), Mode::Backfill);
        assert_eq!(mode_at(every(100), 9_491_400, 9_491_420), Mode::Live);
    }

    #[test]
    fn the_mode_does_not_depend_on_the_mode_before() {
        for from in [Mode::Backfill, Mode::Live] {
            let behind = from.next(Schedule::EveryBlock, block(100), block(200), 20);
            let caught_up = from.next(Schedule::EveryBlock, block(180), block(200), 20);
            assert_eq!((behind, caught_up), (Mode::Backfill, Mode::Live), "{from}");
        }
    }

    #[test]
    fn a_threshold_above_the_head_subtracts_to_block_0() {
        assert_eq!(mode_at(Schedule::EveryBlock, 0, 5), Mode::Live);
        assert_eq!(mode_at(every(100), 0, 119), Mode::Live);
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn the_first_blocks_set_the_rate() {
        let mut rate = Ewma::new(MINUTE);

        assert_eq!(rate.record(500, Duration::from_secs(40)), 12.5);
    }

    #[test]
    fn a_steady_rate_stays() {
        let mut rate = Ewma::new(MINUTE);

        let rates: Vec<f32> = (0..5).map(|_| rate.record(100, MINUTE)).collect();

        assert_eq!(rates, [100.0 / 60.0; 5]);
    }

    #[test]
    fn a_window_at_a_new_rate_moves_the_rate_63_percent_of_the_way() {
        let mut rate = Ewma::new(MINUTE);
        rate.record(600, MINUTE);

        let after_a_window = rate.record(1_200, MINUTE);
        let after_a_second = rate.record(20, Duration::from_secs(1));

        assert!((after_a_window - 16.32).abs() < 0.01, "{after_a_window}");
        assert!((after_a_second - 16.38).abs() < 0.01, "{after_a_second}");
    }

    #[test]
    fn a_stretch_of_no_time_leaves_the_rate() {
        let mut rate = Ewma::new(MINUTE);
        rate.record(600, MINUTE);

        assert_eq!(rate.record(500, Duration::ZERO), 10.0);
        assert_eq!(Ewma::new(MINUTE).record(500, Duration::ZERO), 0.0);
    }
}
