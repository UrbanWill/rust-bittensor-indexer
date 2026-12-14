//! Where each job is.

use crate::{BlockNumber, JobName, JobStart, Schedule, Start, Timestamp, newest_scheduled};
use std::fmt;
use std::time::Duration;

/// Whether a job is catching up to the head or following it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Reading old blocks in large batches.
    Backfill,
    /// Following the head one block at a time.
    Live,
}

impl Mode {
    /// Every mode.
    pub const ALL: [Mode; 2] = [Self::Backfill, Self::Live];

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

impl serde::Serialize for Mode {
    /// Writes the column name, `"backfill"` or `"live"`.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

const BEHIND_BLOCKS: u32 = 50;

/// The mode of a job whose last block is `last_block` when the finalized head is `head`.
///
/// The job is behind, and in `Backfill`, while `last_block` is below the newest block `schedule`
/// selects at or below `head - BEHIND_BLOCKS`. Otherwise it is `Live`. So a job every 100 blocks
/// is not behind when the head reaches its next block, only when that block is `BEHIND_BLOCKS`
/// blocks old and still not its last. Nothing else counts, so the mode is never stored.
pub fn mode(schedule: Schedule, last_block: BlockNumber, head: BlockNumber) -> Mode {
    let due = BlockNumber::new(head.get().saturating_sub(BEHIND_BLOCKS));
    if last_block < newest_scheduled(schedule, due) {
        Mode::Backfill
    } else {
        Mode::Live
    }
}

/// A job's `checkpoint` row.
#[derive(Clone, Debug, PartialEq)]
pub struct Checkpoint {
    /// The job's name, such as `prices`.
    pub worker: String,
    /// The `jobs.<name>.start` setting the row was created with. `None` for a row from before
    /// the setting was stored.
    pub start: Option<Start>,
    /// Where the job's history starts, fixed on its first run.
    pub start_block: BlockNumber,
    /// The chain time of the first block the job committed, which is `start_block` or the first
    /// block after it that the job reads. `None` before that commit, and for a job that
    /// committed before the column existed and has no stored row to take the time from.
    pub start_block_ts: Option<Timestamp>,
    /// The last block committed.
    pub last_block: BlockNumber,
    /// The chain time of `last_block`. `None` before the first commit, and after
    /// `checkpoint set` until the next commit, because the time of the block it moved to is not
    /// stored.
    pub last_block_ts: Option<Timestamp>,
    /// The finalized head when `last_block` was committed. `None` before the first commit.
    pub target_block: Option<BlockNumber>,
    /// Blocks of chain covered per second.
    pub blocks_per_sec: f32,
    /// When the last commit happened.
    pub updated_at: Timestamp,
}

impl Checkpoint {
    /// The last block the job committed. `None` before its first commit, when `last_block` is
    /// the block before `start_block`, from which the job's reads go on.
    pub fn committed(&self) -> Option<BlockNumber> {
        (self.last_block >= self.start_block).then_some(self.last_block)
    }

    /// The job the row belongs to. `None` for a worker no job has.
    pub fn job(&self) -> Option<JobName> {
        JobName::of(&self.worker)
    }

    /// Where the job's history starts, or `None` while the time of that block is not known.
    pub fn start(&self) -> Option<JobStart> {
        self.start_block_ts.map(|ts| JobStart {
            block: self.start_block,
            ts,
        })
    }

    /// The chain time from the first block the job committed to the last, in whole seconds.
    ///
    /// `None` while one of the two times is not known: before the first commit, and after
    /// `checkpoint set` until the next commit, because a row moved back has no `last_block_ts`.
    ///
    /// A yield is measured over the last 30 days of this span, so the span of a yield on a
    /// subnet older than the job's history is the smaller of the two.
    pub fn history(&self) -> Option<Duration> {
        let first = self.start_block_ts?;
        let secs = self.last_block_ts?.0.signed_duration_since(first.0);
        u64::try_from(secs.num_seconds())
            .ok()
            .map(Duration::from_secs)
    }
}

/// The row of `job` among `checkpoints`. `None` when the job has no row.
pub fn checkpoint_of(checkpoints: &[Checkpoint], job: JobName) -> Option<&Checkpoint> {
    checkpoints
        .iter()
        .find(|checkpoint| checkpoint.job() == Some(job))
}

/// How far a job is from the newest block its schedule selects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress {
    /// Whether the job is behind, by `mode`.
    pub mode: Mode,
    /// Blocks from `last_block` to the newest scheduled block.
    pub lag: u32,
    /// The share of the job's range committed, from 0 to 100.
    pub percent_done: f64,
    /// How long the backfill needs at its current rate. `None` in live mode and at rate 0.
    pub eta: Option<Duration>,
}

impl Progress {
    /// The ETA in whole seconds, rounded to the nearest.
    pub fn eta_secs(&self) -> Option<u64> {
        self.eta.map(|eta| {
            eta.as_secs()
                .saturating_add(u64::from(eta.subsec_nanos() >= 500_000_000))
        })
    }
}

impl fmt::Display for Progress {
    /// Prints `lag=2 done=100.0% eta=-`, or `eta=1888s` with an ETA.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "lag={} done={:.1}% eta=", self.lag, self.percent_done)?;
        match self.eta_secs() {
            Some(secs) => write!(f, "{secs}s"),
            None => f.write_str("-"),
        }
    }
}

/// Where the job behind `cp` stands, measured to the newest block `schedule` selects at or below
/// `head`.
pub fn progress(cp: &Checkpoint, schedule: Schedule, head: BlockNumber) -> Progress {
    let newest = newest_scheduled(schedule, head);
    let lag = newest.get().saturating_sub(cp.last_block.get());
    let mode = mode(schedule, cp.last_block, head);
    let eta = match mode {
        Mode::Backfill if cp.blocks_per_sec > 0.0 => {
            Duration::try_from_secs_f64(f64::from(lag) / f64::from(cp.blocks_per_sec)).ok()
        }
        Mode::Backfill | Mode::Live => None,
    };

    Progress {
        mode,
        lag,
        percent_done: percent_done(cp, newest),
        eta,
    }
}

/// Where the job behind `cp` stands, measured with the schedule of its job. `None` for a worker
/// no job has.
pub fn progress_of(cp: &Checkpoint, head: BlockNumber) -> Option<Progress> {
    cp.job().map(|job| progress(cp, job.schedule(), head))
}

fn percent_done(cp: &Checkpoint, newest: BlockNumber) -> f64 {
    match newest.get().checked_sub(cp.start_block.get()) {
        Some(span) if span > 0 => {
            let done = cp.last_block.get().saturating_sub(cp.start_block.get());
            (f64::from(done) / f64::from(span) * 100.0).clamp(0.0, 100.0)
        }
        _ => 100.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use std::num::NonZeroU32;

    #[test]
    fn a_mode_writes_its_name() {
        for (mode, name) in [(Mode::Backfill, "backfill"), (Mode::Live, "live")] {
            assert_eq!(mode.as_str(), name);
            assert_eq!(mode.to_string(), name);
        }
    }

    fn cp(start: u32, last: u32, blocks_per_sec: f32) -> Checkpoint {
        let ts = Timestamp(Utc.timestamp_opt(1_739_482_836, 0).unwrap());
        Checkpoint {
            worker: "job".to_owned(),
            start: None,
            start_block: BlockNumber::new(start),
            start_block_ts: None,
            last_block: BlockNumber::new(last),
            last_block_ts: Some(ts),
            target_block: Some(BlockNumber::new(last)),
            blocks_per_sec,
            updated_at: ts,
        }
    }

    fn every(k: u32) -> Schedule {
        Schedule::Every(NonZeroU32::new(k).unwrap())
    }

    fn mode_at(schedule: Schedule, last: u32, head: u32) -> Mode {
        mode(schedule, BlockNumber::new(last), BlockNumber::new(head))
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
            mode_at(Schedule::EveryBlock, 9_491_295, 9_491_345),
            Mode::Live
        );
        assert_eq!(
            mode_at(Schedule::EveryBlock, 9_491_294, 9_491_345),
            Mode::Backfill
        );
    }

    #[test]
    fn a_job_every_100_blocks_stays_live_when_the_head_reaches_its_next_block() {
        for head in [9_491_399, 9_491_400, 9_491_449] {
            assert_eq!(mode_at(every(100), 9_491_300, head), Mode::Live, "{head}");
        }
        assert_eq!(mode_at(every(100), 9_491_300, 9_491_450), Mode::Backfill);
        assert_eq!(mode_at(every(100), 9_491_400, 9_491_450), Mode::Live);
    }

    #[test]
    fn a_threshold_above_the_head_subtracts_to_block_0() {
        assert_eq!(mode_at(Schedule::EveryBlock, 0, 5), Mode::Live);
        assert_eq!(mode_at(every(100), 0, 149), Mode::Live);
    }

    fn first_committed_at(first_block_secs: i64) -> Checkpoint {
        let first = Utc.timestamp_opt(first_block_secs, 0).unwrap();
        Checkpoint {
            start_block_ts: Some(Timestamp(first)),
            ..cp(9_260_462, 9_491_345, 0.0)
        }
    }

    #[test]
    fn a_history_is_the_chain_time_from_the_first_committed_block_to_the_last() {
        let history = |first| first_committed_at(first).history().map(|d| d.as_secs());

        assert_eq!(history(1_739_482_836), Some(0));
        assert_eq!(history(1_739_438_556), Some(44_280));
        assert_eq!(history(1_736_026_836), Some(3_456_000));
    }

    #[test]
    fn a_job_that_has_committed_nothing_has_no_history() {
        let fresh = cp(9_260_462, 9_260_461, 0.0);

        assert_eq!(fresh.history(), None);
    }

    #[test]
    fn a_row_moved_back_has_no_history_until_its_next_commit() {
        let moved_back = Checkpoint {
            last_block_ts: None,
            ..first_committed_at(1_739_396_436)
        };

        assert_eq!(moved_back.history(), None);
    }

    fn at(schedule: Schedule, cp: &Checkpoint, head: u32) -> Progress {
        progress(cp, schedule, BlockNumber::new(head))
    }

    #[test]
    fn every_100_lag_is_zero_until_next_multiple() {
        let cp = cp(9_490_000, 9_490_800, 0.0);

        for head in [9_490_800, 9_490_845, 9_490_899] {
            assert_eq!(at(every(100), &cp, head).lag, 0, "head {head}");
        }
        assert_eq!(at(every(100), &cp, 9_490_900).lag, 100);
    }

    #[test]
    fn caught_up_scheduled_job_reads_100_only_with_the_newest_scheduled_denominator() {
        let caught_up = cp(9_382_000, 9_612_000, 0.0);
        let behind = cp(9_382_000, 9_611_500, 0.0);

        let done = at(every(500), &caught_up, 9_612_345);
        assert_eq!((done.lag, done.percent_done), (0, 100.0));

        let one_snapshot_back = at(every(500), &behind, 9_612_345);
        assert_eq!(one_snapshot_back.lag, 500);
        assert!(one_snapshot_back.percent_done < 100.0);
    }

    #[test]
    fn an_every_block_job_measures_to_the_head() {
        let cp = cp(9_260_462, 9_450_000, 21.9);

        let p = at(Schedule::EveryBlock, &cp, 9_491_345);

        assert_eq!(p.lag, 41_345);
        assert_eq!(format!("{:.1}", p.percent_done), "82.1");
    }

    #[test]
    fn a_row_with_nothing_committed_is_0_percent() {
        let cp = cp(9_260_462, 9_260_461, 0.0);

        let p = at(Schedule::EveryBlock, &cp, 9_491_345);

        assert_eq!(p.percent_done, 0.0);
        assert_eq!(p.lag, 230_884);
    }

    #[test]
    fn a_divisor_that_is_not_positive_is_100_percent() {
        let at_start = cp(9_491_300, 9_491_300, 0.0);
        assert_eq!(at(every(100), &at_start, 9_491_345).percent_done, 100.0);

        let before_start = cp(9_491_300, 9_491_299, 0.0);
        assert_eq!(at(every(100), &before_start, 9_491_345).percent_done, 100.0);

        let head_below_start = cp(9_491_300, 9_491_299, 1.0);
        assert_eq!(
            at(Schedule::EveryBlock, &head_below_start, 9_000_000).percent_done,
            100.0
        );
    }

    #[test]
    fn a_row_past_the_newest_scheduled_block_has_no_lag_and_stays_within_100() {
        let cp = cp(9_491_000, 9_491_343, 0.0);

        let p = at(Schedule::EveryBlock, &cp, 9_491_300);

        assert_eq!((p.lag, p.percent_done), (0, 100.0));
    }

    #[test]
    fn progress_of_measures_with_the_schedule_of_the_worker_and_skips_an_unknown_one() {
        let mut row = cp(9_260_462, 9_450_000, 21.9);
        let head = BlockNumber::new(9_491_345);

        row.worker = "prices".to_owned();
        assert_eq!(
            progress_of(&row, head),
            Some(progress(&row, Schedule::EveryBlock, head))
        );

        row.worker = "newer-job".to_owned();
        assert_eq!(progress_of(&row, head), None);
    }

    #[test]
    fn live_mode_has_no_eta() {
        let cp = cp(100, 150, 5.0);

        let p = at(Schedule::EveryBlock, &cp, 200);

        assert_eq!((p.mode, p.lag, p.eta), (Mode::Live, 50, None));
        assert_eq!(at(Schedule::EveryBlock, &cp, 201).mode, Mode::Backfill);
    }

    #[test]
    fn a_rate_of_zero_has_no_eta() {
        let cp = cp(100, 150, 0.0);

        assert_eq!(at(Schedule::EveryBlock, &cp, 1_000).eta, None);
    }

    #[test]
    fn a_backfill_eta_is_the_lag_over_the_rate() {
        let cp = cp(9_260_462, 9_450_000, 21.9);

        let eta = at(Schedule::EveryBlock, &cp, 9_491_345).eta.unwrap();

        assert!((eta.as_secs_f64() - 1_887.9).abs() < 0.01, "{eta:?}");
    }

    #[test]
    fn a_rate_too_small_for_a_duration_has_no_eta() {
        let cp = cp(100, 150, f32::MIN_POSITIVE);

        assert_eq!(at(Schedule::EveryBlock, &cp, 1_000).eta, None);
    }

    #[test]
    fn displays_the_lag_the_percent_and_the_eta_for_a_log_line() {
        let live = Progress {
            mode: Mode::Live,
            lag: 2,
            percent_done: 99.9909,
            eta: None,
        };
        let backfill = Progress {
            mode: Mode::Backfill,
            lag: 41_345,
            percent_done: 82.092,
            eta: Some(Duration::from_secs_f64(1_887.9)),
        };

        assert_eq!(live.to_string(), "lag=2 done=100.0% eta=-");
        assert_eq!(backfill.to_string(), "lag=41345 done=82.1% eta=1888s");
    }

    #[test]
    fn displays_the_eta_rounded_to_the_nearest_second() {
        let eta = |millis| Progress {
            mode: Mode::Backfill,
            lag: 1,
            percent_done: 0.0,
            eta: Some(Duration::from_millis(millis)),
        };

        assert_eq!(eta(1_499).to_string(), "lag=1 done=0.0% eta=1s");
        assert_eq!(eta(1_500).to_string(), "lag=1 done=0.0% eta=2s");
        assert_eq!(eta(0).to_string(), "lag=1 done=0.0% eta=0s");
    }
}
