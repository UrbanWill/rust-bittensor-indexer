//! Running one job: the checkpoint its reads go on from, and a run over a range with an end.

use crate::writer::{DEFAULT_COMMIT_RETRY_FOR, commit_policy, report_start};
use crate::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, Job, ReadPlan, RunnerDeps, RunnerError, Supervisor,
};
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{
    BlockNumber, BlockRef, BlockState, Checkpoint, Mode, Start, Timestamp, first_readable,
    newest_scheduled, retention_covers, start_block,
};
use bt_store::{Store, StoreError};
use std::fmt;
use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// The default number of blocks in the channel from a job's reads to its writer,
/// `ingest.channel_capacity`.
pub const DEFAULT_CHANNEL_CAPACITY: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// What a job reads and commits with in one mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeSettings {
    /// The blocks the job reads at once.
    pub concurrency: NonZeroUsize,
    /// When the job's writer commits.
    pub batch: BatchSettings,
}

impl ModeSettings {
    /// The defaults of `ingest.backfill.*`.
    pub const BACKFILL: ModeSettings = ModeSettings {
        concurrency: NonZeroUsize::new(8).unwrap(),
        batch: BatchSettings::BACKFILL,
    };

    /// The defaults of `ingest.live.*`.
    pub const LIVE: ModeSettings = ModeSettings {
        concurrency: NonZeroUsize::new(4).unwrap(),
        batch: BatchSettings::LIVE,
    };
}

/// A job's settings in each mode, and how far below the head it still counts as live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobModes {
    /// The settings of a job that is behind, `ingest.backfill.*`.
    pub backfill: ModeSettings,
    /// The settings of a job that follows the head, `ingest.live.*`.
    pub live: ModeSettings,
    /// The blocks `Mode::next` subtracts from the head, `ingest.live_threshold`.
    pub live_threshold: u32,
}

impl JobModes {
    /// The settings of `mode`.
    pub fn settings(&self, mode: Mode) -> ModeSettings {
        match mode {
            Mode::Backfill => self.backfill,
            Mode::Live => self.live,
        }
    }

    /// These settings with at most `reads` blocks read at once in either mode.
    pub fn capped(mut self, reads: NonZeroUsize) -> JobModes {
        self.backfill.concurrency = self.backfill.concurrency.min(reads);
        self.live.concurrency = self.live.concurrency.min(reads);
        self
    }
}

impl Default for JobModes {
    fn default() -> Self {
        JobModes {
            backfill: ModeSettings::BACKFILL,
            live: ModeSettings::LIVE,
            live_threshold: 20,
        }
    }
}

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

/// Returns `job`'s checkpoint, which its reads go on from. `start` is `jobs.<name>.start`, and
/// `head` the finalized head.
///
/// On the job's first run it resolves `start` to a block, never below `spec_floor`, and creates
/// the row with that `start_block` and with `start` as its setting. A `Window` start reads the
/// time of the head and searches the chain for the first block of the window, which
/// `Chain::first_block_of_window` describes. Every other start makes no node call, except a
/// `Block` start of a job whose table has a retention policy, which reads the time of the head
/// and of that block.
///
/// A later run keeps the stored row, so `start_block` never moves. It fails with
/// `StartError::Changed` when `start` is not the setting the row was created with. A row from
/// before the setting was stored takes `start` and logs that it did.
///
/// A later run of a job whose table has a retention policy, and whose next block is older than
/// its window, skips to the first block of the window, as `past_what_is_kept` says. That costs
/// the time of the head, the time of the next block when nothing is committed, and the search.
///
/// A start that reaches back further than the job's table keeps rows fails on every run. Sets
/// the job's progress metrics from the row, so the age of its last commit carries over a
/// restart.
pub async fn open_checkpoint<J: Job, S: BlockSource>(
    store: &Store,
    chain: &Chain<S>,
    job: &J,
    start: Start,
    head: BlockRef,
    spec_floor: Option<BlockNumber>,
) -> Result<Checkpoint, StartError> {
    let kept = match J::HISTORY_TABLE {
        Some(table) => store.retention(table).await?.map(|kept| (table, kept)),
        None => None,
    };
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
            store
                .create_checkpoint(J::NAME, Mode::Backfill, block, start)
                .await?;
            store.checkpoint(J::NAME).await?
        }
        Err(err) => return Err(err.into()),
    };
    report_start(J::NAME, &cp);

    Ok(cp)
}

/// The stored row `cp` of a job whose `table` drops rows older than `kept`, after a skip past
/// the blocks whose rows the table would drop.
///
/// When the next block the job reads is older than the job's window, or than `kept` for a start
/// that is no window, the job would write rows that retention drops at its next run. The row
/// then moves to the first block of that window at `head`: its `start_block` is that block, it
/// holds nothing committed, and a `warn` line says how far it moved. The rows below stay, as
/// after `checkpoint reset`. Otherwise `cp` is returned as it is.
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
    // A row with nothing committed, or moved back by `checkpoint set`, holds no time.
    let stored_ts = (cp.last_block >= cp.start_block && cp.last_block_ts.0.timestamp() != 0)
        .then_some(cp.last_block_ts);
    let next_ts = match stored_ts {
        Some(ts) => ts,
        None => chain.timestamp(chain.block_ref(next).await?).await?.0,
    };
    let behind = head_state
        .ts
        .0
        .signed_duration_since(next_ts.0)
        .to_std()
        .unwrap_or_default();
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

/// The stored row `cp` when it was created with `start`, or once it has adopted `start`.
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

/// The block `job` starts at on its first run.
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

/// The chain time from `block` to `head`.
async fn age<S: BlockSource>(
    chain: &Chain<S>,
    head: BlockRef,
    block: BlockNumber,
) -> Result<Duration, ChainError> {
    let head = chain.block_state(head).await?;
    let (ts, _) = chain.timestamp(chain.block_ref(block).await?).await?;

    Ok(head
        .ts
        .0
        .signed_duration_since(ts.0)
        .to_std()
        .unwrap_or_default())
}

/// The job's row, created on its first run with `first` as its `start_block`.
async fn open_at<J: Job>(store: &Store, first: BlockNumber) -> Result<Checkpoint, StoreError> {
    store
        .create_checkpoint(J::NAME, Mode::Backfill, first, Start::Block(first))
        .await?;
    let cp = store.checkpoint(J::NAME).await?;
    report_start(J::NAME, &cp);

    Ok(cp)
}

/// Indexes `job` over `range`, in order, with the default settings of each mode, and returns
/// once the last block is committed. The range's last block stands for the head, so the run
/// looks it up first, and fails at once when the node does not have it. A job that keeps a
/// history reads each block its schedule selects in the range, and a snapshot job only the
/// newest one. On its first run the job starts at the range's first block. A later run
/// continues from the job's checkpoint.
pub async fn run_range<J: Job, S: BlockSource>(
    job: J,
    chain: Chain<S>,
    store: &Store,
    range: RangeInclusive<BlockNumber>,
) -> Result<(), RunnerError> {
    let (first, last) = range.into_inner();
    let plan = ReadPlan {
        from: open_at::<J>(store, first).await?,
        until: Some(last),
    };
    let head = BlockState {
        at: chain.block_ref(last).await?,
        ts: Timestamp(Default::default()),
    };
    let (_heads, head) = watch::channel(Some(head));
    let deps = RunnerDeps {
        chain: Arc::new(chain.for_worker(J::NAME)),
        store: store.clone(),
        head,
    };

    let mut supervisor = Supervisor::new(CancellationToken::new());
    supervisor.spawn_job(
        job,
        deps,
        plan,
        JobModes::default(),
        DEFAULT_CHANNEL_CAPACITY,
        commit_policy(DEFAULT_COMMIT_RETRY_FOR),
    );
    supervisor
        .run(DEFAULT_SHUTDOWN_TIMEOUT)
        .await
        .map_err(|failed| failed.error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reads(modes: JobModes) -> (usize, usize) {
        (
            modes.backfill.concurrency.get(),
            modes.live.concurrency.get(),
        )
    }

    #[test]
    fn a_cap_lowers_the_reads_at_once_of_each_mode_above_it() {
        let modes = JobModes::default();
        let cap = |n| modes.capped(NonZeroUsize::new(n).unwrap());

        assert_eq!(reads(modes), (8, 4));
        assert_eq!(reads(cap(2)), (2, 2));
        assert_eq!(reads(cap(6)), (6, 4));
        assert_eq!(reads(cap(16)), (8, 4));
    }

    #[test]
    fn a_retention_age_prints_in_days_or_in_seconds() {
        assert_eq!(Kept(Duration::from_secs(4 * 86_400)).to_string(), "4 days");
        assert_eq!(Kept(Duration::from_secs(90_000)).to_string(), "90000 s");
    }

    #[test]
    fn a_cap_changes_only_the_reads_at_once() {
        let modes = JobModes::default();
        let capped = modes.capped(NonZeroUsize::MIN);

        assert_eq!(capped.backfill.batch, modes.backfill.batch);
        assert_eq!(capped.live.batch, modes.live.batch);
        assert_eq!(capped.live_threshold, modes.live_threshold);
    }
}
