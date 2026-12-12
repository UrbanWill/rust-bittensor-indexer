//! Whether each job that `ingest` runs follows the head.

use crate::{BlockNumber, Checkpoint, Schedule, newest_scheduled, progress, schedules};
use std::fmt;

/// A job that is not ready, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotReady {
    /// The job's name, such as `epochs`.
    pub worker: String,
    /// Why, such as `backfill, 41345 blocks behind`.
    pub reason: String,
}

impl fmt::Display for NotReady {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.worker, self.reason)
    }
}

/// Whether every job in `jobs` follows the finalized head `head`, or the jobs that do not, in
/// the order of the schedule table.
///
/// A job is ready when it has committed a block and is not behind. It is behind when its
/// `last_block` is below the newest block its schedule selects at or below `head - max_lag`, so
/// a job every 100 blocks is not behind the moment the head reaches its next block. A job with
/// no row is not ready.
///
/// A job that `disabled` names does not count, because `ingest` does not run it. Neither does a
/// row of a job the schedule table lacks. How far back a job's history reaches does not count
/// either. `Checkpoint::history` reports that.
pub fn readiness(
    jobs: &[Checkpoint],
    disabled: &[String],
    head: BlockNumber,
    max_lag: u32,
) -> Result<(), Vec<NotReady>> {
    let failing: Vec<NotReady> = schedules()
        .into_iter()
        .filter(|(worker, _)| !disabled.iter().any(|off| off == worker))
        .filter_map(|(worker, schedule)| {
            let reason = match jobs.iter().find(|cp| cp.worker == worker) {
                Some(cp) => why_not_ready(cp, schedule, head, max_lag)?,
                None => "no checkpoint".to_owned(),
            };
            Some(NotReady {
                worker: worker.to_owned(),
                reason,
            })
        })
        .collect();

    if failing.is_empty() {
        Ok(())
    } else {
        Err(failing)
    }
}

fn why_not_ready(
    cp: &Checkpoint,
    schedule: Schedule,
    head: BlockNumber,
    max_lag: u32,
) -> Option<String> {
    let due = newest_scheduled(
        schedule,
        BlockNumber::new(head.get().saturating_sub(max_lag)),
    );
    if cp.last_block < due {
        let lag = progress(cp, schedule, head).lag;
        return Some(format!("{}, {lag} blocks behind", cp.mode));
    }

    (cp.last_block < cp.start_block).then(|| "no block committed".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Mode, Timestamp};
    use chrono::{TimeZone, Utc};

    fn cp(worker: &str, start: u32, last: u32) -> Checkpoint {
        let ts = Timestamp(Utc.timestamp_opt(1_739_482_836, 0).unwrap());
        Checkpoint {
            worker: worker.to_owned(),
            mode: Mode::Live,
            start: None,
            start_block: BlockNumber::new(start),
            start_block_ts: None,
            last_block: BlockNumber::new(last),
            last_block_ts: ts,
            target_block: BlockNumber::new(last),
            blocks_per_sec: 0.0,
            updated_at: ts,
        }
    }

    /// Every job started at the newest block its schedule selects at or below `head`, and has
    /// committed that block and no other.
    fn started_at_the_head(head: u32) -> Vec<Checkpoint> {
        schedules()
            .into_iter()
            .map(|(worker, schedule)| {
                let newest = newest_scheduled(schedule, BlockNumber::new(head)).get();
                cp(worker, newest, newest)
            })
            .collect()
    }

    fn replace(mut jobs: Vec<Checkpoint>, row: Checkpoint) -> Vec<Checkpoint> {
        for cp in &mut jobs {
            if cp.worker == row.worker {
                *cp = row.clone();
            }
        }
        jobs
    }

    fn failing(jobs: &[Checkpoint], head: u32) -> Vec<String> {
        match readiness(jobs, &[], BlockNumber::new(head), 50) {
            Ok(()) => Vec::new(),
            Err(jobs) => jobs.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn jobs_with_no_history_are_ready_while_they_follow_the_head() {
        let head = 9_490_862;
        let jobs = started_at_the_head(head);

        assert_eq!(failing(&jobs, head), Vec::<String>::new());
        assert_eq!(failing(&jobs, head + 37), Vec::<String>::new());
        assert_eq!(
            failing(&jobs, head + 51),
            [
                "prices: live, 51 blocks behind",
                "epochs: live, 51 blocks behind"
            ]
        );
    }

    fn validators_and_identities_at(last: u32, head: u32) -> Vec<Checkpoint> {
        let jobs = replace(started_at_the_head(head), cp("validators", 9_260_000, last));
        replace(jobs, cp("identities", 9_260_000, last))
    }

    #[test]
    fn a_job_every_100_blocks_stays_ready_when_the_head_reaches_its_next_block() {
        let jobs = validators_and_identities_at(9_490_800, 9_490_900);

        assert_eq!(failing(&jobs, 9_490_900), Vec::<String>::new());
    }

    #[test]
    fn a_job_every_100_blocks_is_behind_once_its_next_block_is_more_than_50_old() {
        let jobs = validators_and_identities_at(9_490_800, 9_490_951);

        assert_eq!(
            failing(&jobs, 9_490_951),
            [
                "validators: live, 100 blocks behind",
                "identities: live, 100 blocks behind",
            ]
        );
    }

    #[test]
    fn a_job_every_500_blocks_stays_ready_when_the_head_reaches_its_next_block() {
        let jobs = replace(
            started_at_the_head(9_491_000),
            cp("baskets", 9_260_500, 9_490_500),
        );

        assert_eq!(failing(&jobs, 9_491_000), Vec::<String>::new());
    }

    #[test]
    fn a_backfill_names_its_mode_and_its_lag() {
        let mut epochs = cp("epochs", 9_260_462, 9_450_000);
        epochs.mode = Mode::Backfill;
        let jobs = replace(started_at_the_head(9_491_345), epochs);

        assert_eq!(
            failing(&jobs, 9_491_345),
            ["epochs: backfill, 41345 blocks behind"]
        );
    }

    #[test]
    fn a_job_that_has_committed_no_block_is_not_ready() {
        let head = 9_490_920;
        let jobs = replace(
            started_at_the_head(head),
            cp("validators", 9_490_900, 9_490_899),
        );
        let jobs = replace(jobs, cp("prices", head, head - 1));

        assert_eq!(
            failing(&jobs, head),
            [
                "prices: no block committed",
                "validators: no block committed"
            ]
        );
    }

    #[test]
    fn a_job_without_a_row_is_not_ready_and_a_row_of_no_job_is_ignored() {
        let mut jobs = started_at_the_head(9_490_900);
        jobs.retain(|cp| cp.worker != "baskets");
        jobs.push(cp("newer-job", 0, 0));

        assert_eq!(failing(&jobs, 9_490_900), ["baskets: no checkpoint"]);
        assert_eq!(
            failing(&[], 9_490_900),
            [
                "prices: no checkpoint",
                "validators: no checkpoint",
                "epochs: no checkpoint",
                "baskets: no checkpoint",
                "identities: no checkpoint",
            ]
        );
    }

    #[test]
    fn a_disabled_job_is_ignored_whether_it_lags_or_has_no_row() {
        let head = 9_490_900;
        let mut jobs = replace(
            started_at_the_head(head),
            cp("epochs", 9_260_462, 9_450_000),
        );
        jobs.retain(|cp| cp.worker != "baskets");
        let disabled = ["epochs".to_owned(), "baskets".to_owned()];

        let with_both_off = readiness(&jobs, &disabled, BlockNumber::new(head), 50);

        assert_eq!(with_both_off, Ok(()));
        assert_eq!(
            failing(&jobs, head),
            [
                "epochs: live, 40900 blocks behind",
                "baskets: no checkpoint"
            ]
        );
    }
}
