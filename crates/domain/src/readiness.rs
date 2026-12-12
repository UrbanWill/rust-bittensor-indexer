//! Whether each compat job covers the history its routes read.

use crate::plan::{BLOCK_SECS, first_scheduled};
use crate::{
    BASKETS, BlockNumber, Checkpoint, EPOCHS, IDENTITIES, PRICES, Schedule, VALIDATORS,
    newest_scheduled, progress, schedules,
};
use std::fmt;

/// The stretch `/pools` reads.
const PRICES_BLOCKS: u32 = (26 * 3_600 / BLOCK_SECS) as u32;

/// The stretch the APYs and the root APR read.
const MONTH_BLOCKS: u32 = (31 * 86_400 / BLOCK_SECS) as u32;

/// The history a compat job holds before its routes can answer from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryNeed {
    /// `start_block` at least this many blocks before the head.
    Blocks(u32),
    /// One committed block, the current snapshot.
    OneCommit,
    /// `Blocks(blocks)`, or a `start_block` at or before `from`, the first block the job can
    /// read at all.
    BlocksOrFromBlock {
        /// Blocks before the head.
        blocks: u32,
        /// The first block the job can read.
        from: BlockNumber,
    },
}

/// The history the job named `worker` needs. `basket_floor` is the first block `baskets` can
/// read. `None` for a job no compat route reads.
fn history_need(worker: &str, basket_floor: Option<BlockNumber>) -> Option<HistoryNeed> {
    match worker {
        w if w == PRICES.0 => Some(HistoryNeed::Blocks(PRICES_BLOCKS)),
        w if w == EPOCHS.0 => Some(HistoryNeed::Blocks(MONTH_BLOCKS)),
        w if w == BASKETS.0 => Some(basket_floor.map_or(
            HistoryNeed::Blocks(MONTH_BLOCKS),
            |floor| HistoryNeed::BlocksOrFromBlock {
                blocks: MONTH_BLOCKS,
                from: first_scheduled(BASKETS.1, floor),
            },
        )),
        w if w == VALIDATORS.0 || w == IDENTITIES.0 => Some(HistoryNeed::OneCommit),
        _ => None,
    }
}

/// A compat job that is not ready, and why.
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

/// Whether every compat job in `jobs` is ready at the finalized head `head`, or the jobs that
/// are not, in the order of the schedule table.
///
/// A job is behind when its `last_block` is below the newest block its schedule selects at or
/// below `head - max_lag`, so a job every 100 blocks is not behind the moment the head reaches
/// its next block. A job that is not behind is ready once it holds its `history_need`. A compat
/// job with no row is not ready, and a row no compat route reads is ignored. So is a job that
/// `disabled` names, because `ingest` does not run it.
pub fn readiness(
    jobs: &[Checkpoint],
    disabled: &[String],
    head: BlockNumber,
    max_lag: u32,
    basket_floor: Option<BlockNumber>,
) -> Result<(), Vec<NotReady>> {
    let failing: Vec<NotReady> = schedules()
        .into_iter()
        .filter(|(worker, _)| !disabled.iter().any(|off| off == worker))
        .filter_map(|(worker, schedule)| {
            let need = history_need(worker, basket_floor)?;
            let reason = match jobs.iter().find(|cp| cp.worker == worker) {
                Some(cp) => why_not_ready(cp, schedule, need, head, max_lag)?,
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
    need: HistoryNeed,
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

    let back = head.get().saturating_sub(cp.start_block.get());
    let short = |blocks: u32| format!("starts {back} blocks before the head, needs {blocks}");
    match need {
        HistoryNeed::OneCommit => {
            (cp.last_block < cp.start_block).then(|| "no snapshot committed".to_owned())
        }
        HistoryNeed::Blocks(blocks) => (back < blocks).then(|| short(blocks)),
        HistoryNeed::BlocksOrFromBlock { blocks, from } => {
            (back < blocks && cp.start_block > from).then(|| short(blocks))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Mode, Timestamp};
    use chrono::{TimeZone, Utc};

    const FLOOR: Option<BlockNumber> = Some(BlockNumber::new(8_765_684));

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

    /// Every compat job with a month of history and the newest block its schedule selects at or
    /// below `head` committed.
    fn caught_up(head: u32) -> Vec<Checkpoint> {
        schedules()
            .into_iter()
            .map(|(worker, schedule)| {
                let last = newest_scheduled(schedule, BlockNumber::new(head));
                cp(worker, head.saturating_sub(223_200), last.get())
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
        match readiness(jobs, &[], BlockNumber::new(head), 50, FLOOR) {
            Ok(()) => Vec::new(),
            Err(jobs) => jobs.iter().map(ToString::to_string).collect(),
        }
    }

    fn validators_and_identities_at(last: u32, head: u32) -> Vec<Checkpoint> {
        let jobs = replace(caught_up(head), cp("validators", 9_260_000, last));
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
        let jobs = replace(caught_up(9_491_000), cp("baskets", 9_260_500, 9_490_500));

        assert_eq!(failing(&jobs, 9_491_000), Vec::<String>::new());
    }

    #[test]
    fn a_backfill_names_its_mode_and_its_lag() {
        let mut epochs = cp("epochs", 9_260_462, 9_450_000);
        epochs.mode = Mode::Backfill;
        let jobs = replace(caught_up(9_491_345), epochs);

        assert_eq!(
            failing(&jobs, 9_491_345),
            ["epochs: backfill, 41345 blocks behind"]
        );
    }

    #[test]
    fn a_window_that_reaches_back_too_little_is_not_ready() {
        let jobs = replace(caught_up(9_490_900), cp("prices", 9_485_900, 9_490_900));

        assert_eq!(
            failing(&jobs, 9_490_900),
            ["prices: starts 5000 blocks before the head, needs 7800"]
        );
    }

    #[test]
    fn a_snapshot_job_is_ready_only_after_its_first_commit() {
        let jobs = replace(caught_up(9_490_920), cp("validators", 9_490_900, 9_490_899));

        assert_eq!(
            failing(&jobs, 9_490_920),
            ["validators: no snapshot committed"]
        );
    }

    #[test]
    fn a_compat_job_without_a_row_is_not_ready_and_a_row_no_route_reads_is_ignored() {
        let mut jobs = caught_up(9_490_900);
        jobs.retain(|cp| cp.worker != "baskets");
        jobs.push(cp("newer-job", 0, 0));

        assert_eq!(failing(&jobs, 9_490_900), ["baskets: no checkpoint"]);
        assert_eq!(
            readiness(&[], &[], BlockNumber::new(9_490_900), 50, FLOOR)
                .unwrap_err()
                .len(),
            5
        );
    }

    #[test]
    fn a_disabled_job_is_ignored_whether_it_lags_or_has_no_row() {
        let head = 9_490_900;
        let mut jobs = replace(caught_up(head), cp("epochs", 9_260_462, 9_450_000));
        jobs.retain(|cp| cp.worker != "baskets");
        let disabled = ["epochs".to_owned(), "baskets".to_owned()];

        let with_both_off = readiness(&jobs, &disabled, BlockNumber::new(head), 50, FLOOR);

        assert_eq!(with_both_off, Ok(()));
        assert_eq!(
            failing(&jobs, head),
            [
                "epochs: live, 40900 blocks behind",
                "baskets: no checkpoint"
            ]
        );
    }

    #[test]
    fn baskets_from_the_first_block_after_the_floor_is_ready_with_a_short_window() {
        let head = 8_800_000;
        let from_floor = replace(caught_up(head), cp("baskets", 8_766_000, head));
        let after_floor = replace(caught_up(head), cp("baskets", 8_766_500, head));

        assert_eq!(failing(&from_floor, head), Vec::<String>::new());
        assert_eq!(
            failing(&after_floor, head),
            ["baskets: starts 33500 blocks before the head, needs 223200"]
        );
    }

    #[test]
    fn the_basket_floor_rounds_up_to_the_first_block_baskets_reads() {
        assert_eq!(
            history_need("baskets", FLOOR),
            Some(HistoryNeed::BlocksOrFromBlock {
                blocks: 223_200,
                from: BlockNumber::new(8_766_000),
            })
        );
        assert_eq!(
            history_need("baskets", None),
            Some(HistoryNeed::Blocks(223_200))
        );
    }

    #[test]
    fn each_compat_job_needs_its_window_or_one_snapshot() {
        let needs: Vec<_> = ["prices", "validators", "epochs", "identities", "newer-job"]
            .into_iter()
            .map(|worker| history_need(worker, FLOOR))
            .collect();

        assert_eq!(
            needs,
            [
                Some(HistoryNeed::Blocks(7_800)),
                Some(HistoryNeed::OneCommit),
                Some(HistoryNeed::Blocks(223_200)),
                Some(HistoryNeed::OneCommit),
                None,
            ]
        );
    }
}
