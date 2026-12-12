//! The supervisor: the one set of tasks that holds the head tracker and both stages of every
//! job, and the one token that stops them.

use crate::gap::check_gaps;
use crate::head::{store_fetched_metadata, track_head};
use crate::{CommitRetry, Job, JobModes, ReadPlan, RunnerError, read_stage, write_stage};
use bt_chain::{BlockSource, Chain, FetchedMetadata, RetryPolicy, VersionTable};
use bt_domain::BlockState;
use bt_store::Store;
use std::num::NonZeroUsize;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinError, JoinSet};
use tokio::time;
use tokio_util::sync::CancellationToken;

/// The default time the tasks get to stop after a cancel, `shutdown_timeout`.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

/// What a job's stages take from the process.
pub struct RunnerDeps<S: BlockSource> {
    /// The node the job reads.
    pub chain: Arc<Chain<S>>,
    /// The database the job writes.
    pub store: Store,
    /// The finalized head, with the hash the node finalized. The job never reads past it, and
    /// reads the head block itself at this hash.
    pub head: watch::Receiver<Option<BlockState>>,
}

/// Owns every task of a run. A task starts when it is spawned, and `run` waits for them all.
pub struct Supervisor {
    token: CancellationToken,
    tasks: JoinSet<Result<(), RunnerError>>,
}

impl Supervisor {
    /// A supervisor with no tasks. Cancelling `token` stops every task it spawns.
    pub fn new(token: CancellationToken) -> Supervisor {
        Supervisor {
            token,
            tasks: JoinSet::new(),
        }
    }

    /// Starts the head tracker, which asks the node for its finalized head at once and then
    /// `every` interval. It publishes each new head on `tx`, as the block the node finalized with
    /// its time, and records its number and time in `chain_head`.
    ///
    /// It is the only writer of `table` and of the rows of `runtime_version`. Before it
    /// publishes a head it stores every runtime upgrade at or below that head, so `table` is
    /// complete through the published head. A head whose state reports the spec that `table`
    /// expects costs no request. Otherwise the tracker searches for the upgrade between the
    /// last head it stored and the new one, and reads no older state.
    ///
    /// A poll that fails with a retryable error logs a warning, and the next tick polls again.
    /// The tracker fails, which stops the run, on an error that is not retryable, or once no
    /// poll has succeeded for `give_up_after`.
    pub fn spawn_head<S: BlockSource>(
        &mut self,
        chain: Arc<Chain<S>>,
        store: Store,
        table: Arc<RwLock<VersionTable>>,
        tx: watch::Sender<Option<BlockState>>,
        every: Duration,
        give_up_after: Duration,
    ) {
        let token = self.token.clone();
        let tracking = track_head(chain, store, table, tx, every, give_up_after, token);
        self.tasks.spawn(tracking);
    }

    /// Starts the task that stores, in `runtime_version`, each metadata that a read fetched
    /// from the node. `fetched` is the receiver that `Runtimes::report_fetched` returned.
    pub fn spawn_metadata_store(
        &mut self,
        fetched: mpsc::UnboundedReceiver<FetchedMetadata>,
        store: Store,
    ) {
        let storing = store_fetched_metadata(fetched, store, self.token.clone());
        self.tasks.spawn(storing);
    }

    /// Starts the gap check, which counts the blocks missing below the `prices` checkpoint at
    /// once and then `every` interval, sets `bt_gap_blocks{worker="prices"}` to the count, and
    /// logs an error when it is above 0. A check that fails with a retryable error logs a warning
    /// and waits for the next one. Any other error stops the run.
    pub fn spawn_gap_check(&mut self, store: Store, every: Duration) {
        self.tasks
            .spawn(check_gaps(store, every, self.token.clone()));
    }

    /// Starts `job`'s read stage and its writer, with `channel_capacity` blocks between them.
    /// Each stage takes the settings of the job's mode from `modes`, and a commit that fails
    /// with a retryable error is made again as `commit_retry` says. The waits of those commits
    /// and of the job's node calls show in one `bt_job_retrying` gauge, that of `deps.chain`.
    pub fn spawn_job<J: Job, S: BlockSource>(
        &mut self,
        job: J,
        deps: RunnerDeps<S>,
        plan: ReadPlan,
        modes: JobModes,
        channel_capacity: NonZeroUsize,
        commit_retry: RetryPolicy,
    ) {
        let job = Arc::new(job);
        let retry = CommitRetry {
            policy: commit_retry,
            retrying: deps.chain.retrying().clone(),
        };
        let (tx, rx) = mpsc::channel(channel_capacity.get());
        let reading = read_stage(
            Arc::clone(&job),
            deps.chain,
            deps.head.clone(),
            plan,
            modes,
            tx,
            self.token.clone(),
        );
        self.tasks.spawn(reading);
        let writing = write_stage(
            job,
            deps.store,
            rx,
            deps.head,
            modes,
            retry,
            self.token.clone(),
        );
        self.tasks.spawn(writing);
    }

    /// Waits until every task has ended, and returns `Ok` when each of them returned `Ok`.
    ///
    /// The head tracker, the metadata store, the gap check, and a job whose plan has no `until`,
    /// end only on a cancel or a failure.
    /// A run with such a task is therefore `Ok` only after the token was cancelled from outside.
    /// A job whose plan has an `until` ends by itself once its last block is committed.
    ///
    /// The first task that fails or panics cancels the token, and `run` returns its error once
    /// the other tasks have stopped. A panic is `RunnerError::TaskPanicked`.
    ///
    /// From the cancel on, the tasks have `shutdown_timeout` to stop. `run` then aborts the ones
    /// still running and logs how many as a warning. An abort is not an error, because writes are
    /// idempotent and the next run reads the same blocks again.
    pub async fn run(mut self, shutdown_timeout: Duration) -> Result<(), RunnerError> {
        let mut failed = loop {
            let joined = tokio::select! {
                () = self.token.cancelled() => break None,
                joined = self.tasks.join_next() => joined,
            };
            match joined.map(outcome) {
                None => return Ok(()),
                Some(Ok(())) => {}
                Some(Err(err)) => break Some(err),
            }
        };
        self.token.cancel();

        let stopping = async {
            while let Some(joined) = self.tasks.join_next().await {
                if let Err(err) = outcome(joined) {
                    failed = Some(cause(failed.take(), err));
                }
            }
        };
        if time::timeout(shutdown_timeout, stopping).await.is_err() {
            let aborted = self.tasks.len();
            self.tasks.abort_all();
            while self.tasks.join_next().await.is_some() {}
            tracing::warn!(
                aborted,
                ?shutdown_timeout,
                "aborted the tasks that did not stop in time"
            );
        }

        failed.map_or(Ok(()), Err)
    }
}

fn outcome(joined: Result<Result<(), RunnerError>, JoinError>) -> Result<(), RunnerError> {
    joined.unwrap_or_else(|panic| Err(RunnerError::TaskPanicked(panic)))
}

fn cause(first: Option<RunnerError>, later: RunnerError) -> RunnerError {
    match first {
        None | Some(RunnerError::UpstreamClosed) => later,
        Some(first) => first,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_chain::ChainError;
    use bt_domain::BlockNumber;

    #[tokio::test]
    async fn a_task_that_panics_stops_the_rest_as_task_panicked() {
        let token = CancellationToken::new();
        let mut supervisor = Supervisor::new(token.clone());
        let stop = token.clone();
        supervisor.tasks.spawn(async move {
            stop.cancelled().await;
            Ok(())
        });
        supervisor.tasks.spawn(async { panic!("a bug in a stage") });

        let err = supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT).await.unwrap_err();

        assert!(
            matches!(&err, RunnerError::TaskPanicked(panic) if panic.is_panic()),
            "{err:?}"
        );
        assert!(token.is_cancelled());
    }

    #[tokio::test]
    async fn a_read_error_replaces_the_upstream_closed_it_caused() {
        let token = CancellationToken::new();
        let mut supervisor = Supervisor::new(token.clone());
        supervisor
            .tasks
            .spawn(async { Err(RunnerError::UpstreamClosed) });
        supervisor.tasks.spawn(async move {
            token.cancelled().await;
            Err(ChainError::BlockNotFound(BlockNumber::new(7)).into())
        });

        let err = supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT).await.unwrap_err();

        assert!(
            matches!(
                err,
                RunnerError::Chain(ChainError::BlockNotFound(n)) if n == BlockNumber::new(7)
            ),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn the_first_error_stays_when_the_cancel_causes_another() {
        let token = CancellationToken::new();
        let mut supervisor = Supervisor::new(token.clone());
        supervisor
            .tasks
            .spawn(async { Err(ChainError::BlockNotFound(BlockNumber::new(7)).into()) });
        supervisor.tasks.spawn(async move {
            token.cancelled().await;
            Err(ChainError::BlockNotFound(BlockNumber::new(8)).into())
        });

        let err = supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT).await.unwrap_err();

        assert!(
            matches!(
                err,
                RunnerError::Chain(ChainError::BlockNotFound(n)) if n == BlockNumber::new(7)
            ),
            "{err:?}"
        );
    }
}
