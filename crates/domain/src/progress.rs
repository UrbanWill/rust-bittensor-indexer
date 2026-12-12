//! Where each job is.

use crate::{BlockNumber, JobStart, Schedule, Start, Timestamp, newest_scheduled, schedule_of};
use std::fmt;
use std::str::FromStr;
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

/// Text that names no mode.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("mode {0:?} is not backfill or live")]
pub struct UnknownMode(pub String);

impl FromStr for Mode {
    type Err = UnknownMode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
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
    /// The chain time of `last_block`. The Unix epoch before the first commit.
    pub last_block_ts: Timestamp,
    /// The finalized head when `last_block` was committed.
    pub target_block: BlockNumber,
    /// Blocks of chain covered per second.
    pub blocks_per_sec: f32,
    /// When the last commit happened.
    pub updated_at: Timestamp,
}

impl Checkpoint {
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
        let secs = self.last_block_ts.0.signed_duration_since(first.0);
        u64::try_from(secs.num_seconds())
            .ok()
            .map(Duration::from_secs)
    }
}

/// How far a job is from the newest block its schedule selects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress {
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
    let eta = match cp.mode {
        Mode::Backfill if cp.blocks_per_sec > 0.0 => {
            Duration::try_from_secs_f64(f64::from(lag) / f64::from(cp.blocks_per_sec)).ok()
        }
        Mode::Backfill | Mode::Live => None,
    };

    Progress {
        lag,
        percent_done: percent_done(cp, newest),
        eta,
    }
}

/// Where the job behind `cp` stands, measured with the schedule that `schedule_of` gives its
/// worker. `None` for a worker the table lacks.
pub fn progress_of(cp: &Checkpoint, head: BlockNumber) -> Option<Progress> {
    schedule_of(&cp.worker).map(|schedule| progress(cp, schedule, head))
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

    fn cp(mode: Mode, start: u32, last: u32, blocks_per_sec: f32) -> Checkpoint {
        let ts = Timestamp(Utc.timestamp_opt(1_739_482_836, 0).unwrap());
        Checkpoint {
            worker: "job".to_owned(),
            mode,
            start: None,
            start_block: BlockNumber::new(start),
            start_block_ts: None,
            last_block: BlockNumber::new(last),
            last_block_ts: ts,
            target_block: BlockNumber::new(last),
            blocks_per_sec,
            updated_at: ts,
        }
    }

    fn every(k: u32) -> Schedule {
        Schedule::Every(NonZeroU32::new(k).unwrap())
    }

    /// A row whose last block has the time 1,739,482,836, and whose first block was committed
    /// at `first_block_secs`.
    fn first_committed_at(first_block_secs: i64) -> Checkpoint {
        let first = Utc.timestamp_opt(first_block_secs, 0).unwrap();
        Checkpoint {
            start_block_ts: Some(Timestamp(first)),
            ..cp(Mode::Live, 9_260_462, 9_491_345, 0.0)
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
        let fresh = cp(Mode::Backfill, 9_260_462, 9_260_461, 0.0);

        assert_eq!(fresh.history(), None);
    }

    /// `checkpoint set` clears `last_block_ts` to the Unix epoch until the next commit.
    #[test]
    fn a_row_moved_back_has_no_history_until_its_next_commit() {
        let moved_back = Checkpoint {
            last_block_ts: Timestamp(Utc.timestamp_opt(0, 0).unwrap()),
            ..first_committed_at(1_739_396_436)
        };

        assert_eq!(moved_back.history(), None);
    }

    fn at(schedule: Schedule, cp: &Checkpoint, head: u32) -> Progress {
        progress(cp, schedule, BlockNumber::new(head))
    }

    #[test]
    fn every_100_lag_is_zero_until_next_multiple() {
        let cp = cp(Mode::Live, 9_490_000, 9_490_800, 0.0);

        for head in [9_490_800, 9_490_845, 9_490_899] {
            assert_eq!(at(every(100), &cp, head).lag, 0, "head {head}");
        }
        assert_eq!(at(every(100), &cp, 9_490_900).lag, 100);
    }

    #[test]
    fn caught_up_scheduled_job_reads_100_only_with_the_newest_scheduled_denominator() {
        let caught_up = cp(Mode::Live, 9_382_000, 9_612_000, 0.0);
        let behind = cp(Mode::Live, 9_382_000, 9_611_500, 0.0);

        let done = at(every(500), &caught_up, 9_612_345);
        assert_eq!((done.lag, done.percent_done), (0, 100.0));

        let one_snapshot_back = at(every(500), &behind, 9_612_345);
        assert_eq!(one_snapshot_back.lag, 500);
        assert!(one_snapshot_back.percent_done < 100.0);
    }

    #[test]
    fn an_every_block_job_measures_to_the_head() {
        let cp = cp(Mode::Backfill, 9_260_462, 9_450_000, 21.9);

        let p = at(Schedule::EveryBlock, &cp, 9_491_345);

        assert_eq!(p.lag, 41_345);
        assert_eq!(format!("{:.1}", p.percent_done), "82.1");
    }

    #[test]
    fn a_row_with_nothing_committed_is_0_percent() {
        let cp = cp(Mode::Backfill, 9_260_462, 9_260_461, 0.0);

        let p = at(Schedule::EveryBlock, &cp, 9_491_345);

        assert_eq!(p.percent_done, 0.0);
        assert_eq!(p.lag, 230_884);
    }

    #[test]
    fn a_divisor_that_is_not_positive_is_100_percent() {
        let at_start = cp(Mode::Live, 9_491_300, 9_491_300, 0.0);
        assert_eq!(at(every(100), &at_start, 9_491_345).percent_done, 100.0);

        let before_start = cp(Mode::Live, 9_491_300, 9_491_299, 0.0);
        assert_eq!(at(every(100), &before_start, 9_491_345).percent_done, 100.0);

        let head_below_start = cp(Mode::Backfill, 9_491_300, 9_491_299, 1.0);
        assert_eq!(
            at(Schedule::EveryBlock, &head_below_start, 9_000_000).percent_done,
            100.0
        );
    }

    #[test]
    fn a_row_past_the_newest_scheduled_block_has_no_lag_and_stays_within_100() {
        let cp = cp(Mode::Live, 9_491_000, 9_491_343, 0.0);

        let p = at(Schedule::EveryBlock, &cp, 9_491_300);

        assert_eq!((p.lag, p.percent_done), (0, 100.0));
    }

    #[test]
    fn progress_of_measures_with_the_schedule_of_the_worker_and_skips_an_unknown_one() {
        let mut row = cp(Mode::Backfill, 9_260_462, 9_450_000, 21.9);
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
        let cp = cp(Mode::Live, 100, 150, 5.0);

        assert_eq!(at(Schedule::EveryBlock, &cp, 1_000).eta, None);
    }

    #[test]
    fn a_rate_of_zero_has_no_eta() {
        let cp = cp(Mode::Backfill, 100, 150, 0.0);

        assert_eq!(at(Schedule::EveryBlock, &cp, 1_000).eta, None);
    }

    #[test]
    fn a_backfill_eta_is_the_lag_over_the_rate() {
        let cp = cp(Mode::Backfill, 9_260_462, 9_450_000, 21.9);

        let eta = at(Schedule::EveryBlock, &cp, 9_491_345).eta.unwrap();

        assert!((eta.as_secs_f64() - 1_887.9).abs() < 0.01, "{eta:?}");
    }

    #[test]
    fn a_rate_too_small_for_a_duration_has_no_eta() {
        let cp = cp(Mode::Backfill, 100, 150, f32::MIN_POSITIVE);

        assert_eq!(at(Schedule::EveryBlock, &cp, 1_000).eta, None);
    }

    #[test]
    fn displays_the_lag_the_percent_and_the_eta_for_a_log_line() {
        let live = Progress {
            lag: 2,
            percent_done: 99.9909,
            eta: None,
        };
        let backfill = Progress {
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
            lag: 1,
            percent_done: 0.0,
            eta: Some(Duration::from_millis(millis)),
        };

        assert_eq!(eta(1_499).to_string(), "lag=1 done=0.0% eta=1s");
        assert_eq!(eta(1_500).to_string(), "lag=1 done=0.0% eta=2s");
        assert_eq!(eta(0).to_string(), "lag=1 done=0.0% eta=0s");
    }
}
