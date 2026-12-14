//! Running one job: the checkpoint its reads go on from, and a run over a range with an end.

use crate::writer::report_start;
use crate::{
    DEFAULT_SHUTDOWN_TIMEOUT, Job, JobSettings, ReadPlan, RunnerDeps, RunnerError, Supervisor,
};
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{
    BlockNumber, BlockRef, Checkpoint, Start, Timestamp, first_readable, mode, newest_scheduled,
    retention_covers, start_block,
};
use bt_store::{Store, StoreError};
use std::fmt;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Why a job cannot start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The configured start differs from the one the job's checkpoint was created with.
    #[error(
        "jobs.{worker}.start is `{configured}`, and the checkpoint of {worker} was created with \
         `{stored}`. A start setting takes effect only when a job first runs. To keep the \
         stored history, set jobs.{worker}.start back to `{stored}`. To start {worker} again \
         from `{configured}`, stop ingest and run `bt-indexer checkpoint reset {worker} --yes`"
    )]
    Changed {
        /// The job.
        worker: &'static str,
        /// The setting in the job's checkpoint row.
        stored: Start,
        /// The setting `jobs.<name>.start` holds now.
        configured: Start,
    },
    /// The configured block is below the first block the job can read.
    #[error(
        "jobs.{worker}.start is `{start}`, and {worker} reads no block below {first}. Set it \
         to `full` to start there"
    )]
    BelowFirstBlock {
        /// The job.
        worker: &'static str,
        /// The configured start.
        start: Start,
        /// The first block the job can read.
        first: BlockNumber,
    },
    /// The start reaches back further than the retention policy of the job's table keeps.
    #[error(
        "jobs.{worker}.start is `{start}`, which starts further back than {table} keeps rows. \
         Its retention policy drops rows older than {kept}. Change the policy in a migration \
         first"
    )]
    PastRetention {
        /// The job.
        worker: &'static str,
        /// The configured start.
        start: Start,
        /// The table that holds the job's history.
        table: &'static str,
        /// The age past which the table's retention policy drops a row.
        kept: Kept,
    },
    /// A read of the checkpoint or of the retention policy failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A node call that resolves the start failed.
    #[error(transparent)]
    Chain(#[from] ChainError),
}

/// The age past which a retention policy drops a row. It prints as `4 days`, or in seconds
/// when it is no whole number of days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kept(pub Duration);

const DAY_SECS: u64 = 24 * 60 * 60;

impl fmt::Display for Kept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let secs = self.0.as_secs();
        if secs.is_multiple_of(DAY_SECS) {
            write!(f, "{} days", secs / DAY_SECS)
        } else {
            write!(f, "{secs} s")
        }
    }
}

/// Returns `job`'s checkpoint. The first run creates it from `start`, `jobs.<name>.start`,
/// never below `spec_floor`.
///
/// A later run keeps the stored row, and fails with `StartError::Changed` when `start` differs
/// from the setting it was created with. A job whose next block is older than its table keeps
/// skips to the first block of its window. A start that reaches back further fails.
pub async fn open_checkpoint<J: Job, S: BlockSource>(
    store: &Store,
    chain: &Chain<S>,
    job: &J,
    start: Start,
    head: BlockRef,
    spec_floor: Option<BlockNumber>,
) -> Result<Checkpoint, StartError> {
    let mut kept: Option<(&'static str, Duration)> = None;
    for &table in J::HISTORY_TABLES {
        if let Some(age) = store.retention(table).await?
            && kept.is_none_or(|(_, shortest)| age < shortest)
        {
            kept = Some((table, age));
        }
    }
    let past_retention = |(table, kept)| StartError::PastRetention {
        worker: J::NAME,
        start,
        table,
        kept: Kept(kept),
    };
    if let Some(policy) = kept.filter(|&(_, kept)| !retention_covers(start, Some(kept))) {
        return Err(past_retention(policy));
    }

    let cp = match store.checkpoint(J::NAME).await {
        Ok(cp) => {
            let cp = stored_start::<J>(store, cp, start).await?;
            match kept {
                Some((table, kept)) => {
                    let kept = Kept(kept);
                    past_what_is_kept(store, chain, job, cp, (table, kept), head, spec_floor)
                        .await?
                }
                None => cp,
            }
        }
        Err(StoreError::NotFound) => {
            let block = resolve(chain, job, start, head, spec_floor).await?;
            if let (Start::Block(_), Some(policy)) = (start, kept)
                && block < head.number
                && age(chain, head, block).await? > policy.1
            {
                return Err(past_retention(policy));
            }
            store.create_checkpoint(J::NAME, block, start).await?;
            store.checkpoint(J::NAME).await?
        }
        Err(err) => return Err(err.into()),
    };
    report_start(
        J::NAME,
        &cp,
        mode(job.schedule(), cp.last_block, head.number),
    );

    Ok(cp)
}

async fn past_what_is_kept<J: Job, S: BlockSource>(
    store: &Store,
    chain: &Chain<S>,
    job: &J,
    cp: Checkpoint,
    (table, kept): (&'static str, Kept),
    head: BlockRef,
    spec_floor: Option<BlockNumber>,
) -> Result<Checkpoint, StartError> {
    let Some(next) = cp.last_block.next().filter(|&next| next < head.number) else {
        return Ok(cp);
    };
    let window = match cp.start {
        Some(Start::Window(window)) => window.min(kept.0),
        _ => kept.0,
    };
    let head_state = chain.block_state(head).await?;
    let next_ts = match cp.last_block_ts {
        Some(ts) => ts,
        None => chain.timestamp(chain.block_ref(next).await?).await?.0,
    };
    let behind = elapsed(next_ts, head_state.ts);
    if behind <= window {
        return Ok(cp);
    }
    let first = chain
        .first_block_of_window(head_state, window, first_readable(spec_floor))
        .await?;
    let moved_to = start_block(first, job.schedule(), spec_floor);
    if moved_to <= next {
        return Ok(cp);
    }
    store.skip_to(J::NAME, moved_to).await?;
    tracing::warn!(
        worker = J::NAME,
        from = next.get(),
        to = moved_to.get(),
        table,
        kept = %kept,
        "the job stopped longer than its window, and skips to the window's first block, \
         because retention would drop the rows of the blocks before it. Its history starts \
         there now"
    );

    Ok(store.checkpoint(J::NAME).await?)
}

async fn stored_start<J: Job>(
    store: &Store,
    cp: Checkpoint,
    start: Start,
) -> Result<Checkpoint, StartError> {
    match cp.start {
        Some(stored) if stored == start => Ok(cp),
        Some(stored) => Err(StartError::Changed {
            worker: J::NAME,
            stored,
            configured: start,
        }),
        None => {
            store.adopt_start(J::NAME, start).await?;
            tracing::info!(
                worker = J::NAME,
                start = %start,
                start_block = cp.start_block.get(),
                "the checkpoint is from before start settings were stored, and took the \
                 configured one. Its start block stays"
            );
            Ok(Checkpoint {
                start: Some(start),
                ..cp
            })
        }
    }
}

async fn resolve<J: Job, S: BlockSource>(
    chain: &Chain<S>,
    job: &J,
    start: Start,
    head: BlockRef,
    spec_floor: Option<BlockNumber>,
) -> Result<BlockNumber, StartError> {
    let schedule = job.schedule();
    let first = first_readable(spec_floor);
    let from = match start {
        Start::Head => newest_scheduled(schedule, head.number),
        Start::Full => first,
        Start::Block(block) if block < first => {
            return Err(StartError::BelowFirstBlock {
                worker: J::NAME,
                start,
                first,
            });
        }
        Start::Block(block) => block,
        Start::Window(window) => {
            let head = chain.block_state(head).await?;
            chain.first_block_of_window(head, window, first).await?
        }
    };

    Ok(start_block(from, schedule, spec_floor))
}

async fn age<S: BlockSource>(
    chain: &Chain<S>,
    head: BlockRef,
    block: BlockNumber,
) -> Result<Duration, ChainError> {
    let head = chain.block_state(head).await?;
    let (ts, _) = chain.timestamp(chain.block_ref(block).await?).await?;

    Ok(elapsed(ts, head.ts))
}

fn elapsed(from: Timestamp, to: Timestamp) -> Duration {
    to.0.signed_duration_since(from.0)
        .to_std()
        .unwrap_or_default()
}

async fn open_at<J: Job>(
    store: &Store,
    job: &J,
    first: BlockNumber,
    last: BlockNumber,
) -> Result<Checkpoint, StoreError> {
    store
        .create_checkpoint(J::NAME, first, Start::Block(first))
        .await?;
    let cp = store.checkpoint(J::NAME).await?;
    report_start(J::NAME, &cp, mode(job.schedule(), cp.last_block, last));

    Ok(cp)
}

/// Indexes `job` over `range` with the default settings of each mode, and returns once the
/// last block is committed. The range's last block stands for the head. A later run continues
/// from the job's checkpoint.
pub async fn run_range<J: Job, S: BlockSource>(
    job: J,
    chain: Chain<S>,
    store: &Store,
    range: RangeInclusive<BlockNumber>,
) -> Result<(), RunnerError> {
    let (first, last) = range.into_inner();
    let plan = ReadPlan {
        from: open_at(store, &job, first, last).await?,
        until: Some(last),
    };
    let (_heads, head) = watch::channel(Some(chain.block_ref(last).await?));
    let deps = RunnerDeps {
        chain: Arc::new(chain.for_worker(J::NAME)),
        store: store.clone(),
        head,
    };

    let mut supervisor = Supervisor::new(CancellationToken::new());
    supervisor.spawn_job(job, deps, plan, JobSettings::default());
    supervisor
        .run(DEFAULT_SHUTDOWN_TIMEOUT)
        .await
        .map(|_| ())
        .map_err(|failed| failed.error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retention_age_prints_in_days_or_in_seconds() {
        assert_eq!(Kept(Duration::from_secs(4 * 86_400)).to_string(), "4 days");
        assert_eq!(Kept(Duration::from_secs(90_000)).to_string(), "90000 s");
    }
}
