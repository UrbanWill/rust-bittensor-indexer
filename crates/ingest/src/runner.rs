//! Running one job: the checkpoint its reads go on from, and a run over a range with an end.

use crate::writer::{DEFAULT_COMMIT_RETRY_FOR, commit_policy, report_start};
use crate::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, Job, ReadPlan, RunnerDeps, RunnerError, Supervisor,
};
use bt_chain::{BlockSource, Chain};
use bt_domain::{BlockNumber, BlockState, Checkpoint, Mode, Timestamp, start_block};
use bt_store::{Store, StoreError};
use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::sync::Arc;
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

/// Returns `job`'s checkpoint, which its reads go on from. On the job's first run it creates the
/// row, with the `start_block` that the job's history and schedule give at the finalized head
/// `head`, and never below `spec_floor`. A later run keeps the stored row, so `start_block`
/// never moves. Sets the job's progress metrics from the row, so the age of its last commit
/// carries over a restart.
pub async fn open_checkpoint<J: Job>(
    store: &Store,
    job: &J,
    head: BlockNumber,
    spec_floor: Option<BlockNumber>,
) -> Result<Checkpoint, StoreError> {
    let start = start_block(job.history(), job.schedule(), head, spec_floor);
    open::<J>(store, start).await
}

async fn open<J: Job>(store: &Store, start: BlockNumber) -> Result<Checkpoint, StoreError> {
    store
        .create_checkpoint(J::NAME, Mode::Backfill, start)
        .await?;
    let cp = store.checkpoint(J::NAME).await?;
    report_start(J::NAME, &cp);

    Ok(cp)
}

/// Indexes `job` over `range`, in order, with the default settings of each mode, and returns
/// once the last block is committed. The range's last block stands for the head, so the run
/// looks it up first, and fails at once when the node does not have it. A job with a
/// history reads each block its schedule selects in the range, and a `Latest` job only the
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
        from: open::<J>(store, first).await?,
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
    fn a_cap_changes_only_the_reads_at_once() {
        let modes = JobModes::default();
        let capped = modes.capped(NonZeroUsize::MIN);

        assert_eq!(capped.backfill.batch, modes.backfill.batch);
        assert_eq!(capped.live.batch, modes.live.batch);
        assert_eq!(capped.live_threshold, modes.live_threshold);
    }
}
