//! The supervisor: the one set of tasks that holds the head tracker and both stages of every
//! job, and the one token that stops them.

use crate::error::error_chain;
use crate::gap::check_gaps;
use crate::head::{store_fetched_metadata, track_head};
use crate::read::report_concurrency;
use crate::{
    CommitRetry, Job, JobModes, ReadPlan, RunnerError, Task, TaskFailed, read_stage, write_stage,
};
use bt_chain::{BlockSource, Chain, FetchedMetadata, RetryPolicy, VersionTable};
use bt_domain::{BlockState, mode};
use bt_store::Store;
use std::future::Future;
use std::num::NonZeroUsize;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinError;
use tokio::time;
use tokio_util::sync::CancellationToken;
use tokio_util::task::JoinMap;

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
    tasks: JoinMap<Task, Result<(), RunnerError>>,
}

impl Supervisor {
    /// A supervisor with no tasks. Cancelling `token` stops every task it spawns.
    pub fn new(token: CancellationToken) -> Supervisor {
        Supervisor {
            token,
            tasks: JoinMap::new(),
        }
    }

    fn spawn(
        &mut self,
        task: Task,
        running: impl Future<Output = Result<(), RunnerError>> + Send + 'static,
    ) {
        self.tasks.spawn(task, running);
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
        self.spawn(Task::HeadTracker, tracking);
    }

    /// Starts the task that stores, in `runtime_version`, each metadata that a read fetched
    /// from the node. `fetched` is the receiver that `Runtimes::report_fetched` returned.
    pub fn spawn_metadata_store(
        &mut self,
        fetched: mpsc::UnboundedReceiver<FetchedMetadata>,
        store: Store,
    ) {
        let storing = store_fetched_metadata(fetched, store, self.token.clone());
        self.spawn(Task::MetadataStore, storing);
    }

    /// Starts the gap check, which counts the blocks missing below the `prices` checkpoint at
    /// once, over the history that retention keeps, and then every `every` over the blocks
    /// committed since the check before. It sets `bt_gap_blocks{worker="prices"}` to the count
    /// since the start, and logs an error with the first missing block and the command that
    /// repairs it when a check finds one. A check that fails with a retryable error logs a
    /// warning and waits for the next one. Any other error stops the run.
    pub fn spawn_gap_check(&mut self, store: Store, every: Duration) {
        let checking = check_gaps(store, every, self.token.clone());
        self.spawn(Task::GapCheck, checking);
    }

    /// Starts `job`'s read stage and its writer, with `channel_capacity` blocks between them, and
    /// sets `bt_job_interval_blocks{worker}` and `bt_job_concurrency{worker}`.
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
        let interval = job.schedule().interval();
        metrics::gauge!("bt_job_interval_blocks", "worker" => J::NAME).set(interval);
        let from = &plan.from;
        let head = from.target_block.unwrap_or(from.last_block);
        let at_start = mode(job.schedule(), from.last_block, head);
        report_concurrency(J::NAME, modes.settings(at_start).concurrency);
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
        self.spawn(Task::Read { job: J::NAME }, reading);
        let writing = write_stage(
            job,
            deps.store,
            rx,
            deps.head,
            modes,
            retry,
            self.token.clone(),
        );
        self.spawn(Task::Write { job: J::NAME }, writing);
    }

    /// Waits until every task has ended, and returns `Ok` when each of them returned `Ok`.
    ///
    /// The head tracker, the metadata store, the gap check, and a job whose plan has no `until`,
    /// end only on a cancel or a failure.
    /// A run with such a task is therefore `Ok` only after the token was cancelled from outside.
    /// A job whose plan has an `until` ends by itself once its last block is committed.
    ///
    /// The first task that fails or panics is logged at `error`, with the task, its worker, and
    /// its error chain, and then cancels the token. Each task that fails after it is logged at
    /// `warn`. `run` returns the first error, with its task, once the other tasks have stopped,
    /// unless it was `RunnerError::UpstreamClosed`, which a failed read stage causes in its
    /// writer, and a later error is the cause. A panic is `RunnerError::TaskPanicked`.
    ///
    /// From the cancel on, the tasks have `shutdown_timeout` to stop. `run` then aborts the ones
    /// still running, logs how many as a warning, and returns `Stopped::CutOff`. An abort is not
    /// an error, because writes are idempotent and the next run reads the same blocks again.
    pub async fn run(self, shutdown_timeout: Duration) -> Result<Stopped, TaskFailed> {
        let Supervisor { token, mut tasks } = self;
        let mut failed = loop {
            let joined = tokio::select! {
                () = token.cancelled() => break None,
                joined = tasks.join_next() => joined,
            };
            match joined.map(outcome) {
                None => return Ok(Stopped::InTime),
                Some(Ok(())) => {}
                Some(Err(failure)) => break Some(failure),
            }
        };
        if let Some(first) = &failed {
            tracing::error!(
                task = first.task.kind(),
                worker = first.task.worker(),
                error = %error_chain(&first.error),
                "{} failed, and every task stops",
                first.task
            );
        }
        token.cancel();

        let stopping = async {
            while let Some(joined) = tasks.join_next().await {
                if let Err(later) = outcome(joined) {
                    tracing::warn!(
                        task = later.task.kind(),
                        worker = later.task.worker(),
                        error = %error_chain(&later.error),
                        "{} failed while every task stops",
                        later.task
                    );
                    failed = Some(cause(failed.take(), later));
                }
            }
        };
        let mut stopped = Stopped::InTime;
        if time::timeout(shutdown_timeout, stopping).await.is_err() {
            let aborted = tasks.len();
            stopped = Stopped::CutOff { aborted };
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            tracing::warn!(
                aborted,
                ?shutdown_timeout,
                "aborted the tasks that did not stop in time"
            );
        }

        failed.map_or(Ok(stopped), Err)
    }
}

/// How the tasks of a run that did not fail ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// Each task ended by itself, or within the shutdown timeout of the cancel.
    InTime,
    /// The shutdown timeout passed, and `aborted` tasks were aborted.
    CutOff {
        /// The tasks still running at the timeout.
        aborted: usize,
    },
}

fn outcome(
    (task, joined): (Task, Result<Result<(), RunnerError>, JoinError>),
) -> Result<(), TaskFailed> {
    let error = match joined {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(error)) => error,
        Err(panic) => RunnerError::TaskPanicked(panic),
    };
    Err(TaskFailed { task, error })
}

fn cause(first: Option<TaskFailed>, later: TaskFailed) -> TaskFailed {
    match first {
        None
        | Some(TaskFailed {
            error: RunnerError::UpstreamClosed,
            ..
        }) => later,
        Some(first) => first,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_chain::{Call, ChainError};
    use bt_domain::BlockNumber;
    use serde_json::{Value, json};
    use std::io;
    use std::sync::Mutex;
    use tracing_subscriber::fmt::MakeWriter;

    const PRICES: Task = Task::Read { job: "prices" };

    fn not_found(block: u32) -> RunnerError {
        ChainError::BlockNotFound {
            method: "chain_getBlockHash",
            block: BlockNumber::new(block),
        }
        .into()
    }

    /// The JSON log lines written while it is the default subscriber of this thread.
    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl Lines {
        fn record() -> (
            Lines,
            (tracing::subscriber::DefaultGuard, tracing::Dispatch),
        ) {
            let lines = Lines::default();
            let subscriber = tracing_subscriber::fmt()
                .json()
                .flatten_event(true)
                .with_writer(lines.clone())
                .finish();
            // With a second dispatcher alive, tracing asks each one whether a callsite is on,
            // instead of the one that reached the callsite first, which can be another test's.
            let second = tracing::Dispatch::new(tracing_subscriber::registry());
            let default = tracing::subscriber::set_default(subscriber);
            (lines, (default, second))
        }

        /// Each line's level, `task`, `worker`, `error`, and `message`.
        fn written(&self) -> Vec<Value> {
            let bytes = self.0.lock().unwrap().clone();
            String::from_utf8(bytes)
                .unwrap()
                .lines()
                .map(|line| {
                    let line: Value = serde_json::from_str(line).unwrap();
                    json!({
                        "level": line["level"],
                        "task": line["task"],
                        "worker": line["worker"],
                        "error": line["error"],
                        "message": line["message"],
                    })
                })
                .collect()
        }
    }

    impl io::Write for Lines {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Lines {
        type Writer = Lines;

        fn make_writer(&'a self) -> Lines {
            self.clone()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_task_that_does_not_stop_in_time_is_aborted_and_the_run_says_so() {
        let token = CancellationToken::new();
        let mut supervisor = Supervisor::new(token.clone());
        let stop = token.clone();
        supervisor.spawn(Task::GapCheck, async move {
            stop.cancelled().await;
            Ok(())
        });
        supervisor.spawn(Task::HeadTracker, std::future::pending());
        token.cancel();

        let stopped = supervisor.run(Duration::from_secs(5)).await.unwrap();

        assert_eq!(stopped, Stopped::CutOff { aborted: 1 });
    }

    #[tokio::test]
    async fn a_task_that_panics_stops_the_rest_and_is_named() {
        let token = CancellationToken::new();
        let mut supervisor = Supervisor::new(token.clone());
        let stop = token.clone();
        supervisor.spawn(Task::GapCheck, async move {
            stop.cancelled().await;
            Ok(())
        });
        supervisor.spawn(Task::Write { job: "epochs" }, async {
            panic!("a bug in a stage")
        });

        let err = supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT).await.unwrap_err();

        assert!(
            matches!(&err.error, RunnerError::TaskPanicked(panic) if panic.is_panic()),
            "{err:?}"
        );
        assert_eq!(err.task, Task::Write { job: "epochs" });
        assert_eq!(err.to_string(), "the writer of epochs failed");
        assert!(token.is_cancelled());
    }

    #[tokio::test]
    async fn a_read_error_replaces_the_upstream_closed_it_caused() {
        let token = CancellationToken::new();
        let mut supervisor = Supervisor::new(token.clone());
        supervisor.spawn(Task::Write { job: "prices" }, async {
            Err(RunnerError::UpstreamClosed)
        });
        supervisor.spawn(PRICES, async move {
            token.cancelled().await;
            Err(not_found(7))
        });

        let err = supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT).await.unwrap_err();

        assert_eq!(err.task, PRICES);
        assert_eq!(
            err.error.to_string(),
            "chain_getBlockHash at block 7: the node does not have the block yet"
        );
    }

    #[tokio::test]
    async fn the_first_error_stays_when_the_cancel_causes_another() {
        let token = CancellationToken::new();
        let mut supervisor = Supervisor::new(token.clone());
        supervisor.spawn(PRICES, async { Err(not_found(7)) });
        supervisor.spawn(Task::HeadTracker, async move {
            token.cancelled().await;
            Err(not_found(8))
        });

        let err = supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT).await.unwrap_err();

        assert_eq!(err.task, PRICES);
        assert_eq!(
            err.error.to_string(),
            "chain_getBlockHash at block 7: the node does not have the block yet"
        );
    }

    #[tokio::test]
    async fn the_first_error_is_one_error_line_that_names_the_job_and_the_task() {
        let (lines, _recording) = Lines::record();
        let token = CancellationToken::new();
        let mut supervisor = Supervisor::new(token.clone());
        let lost = ChainError::Timeout {
            call: Call::at("state_call", BlockNumber::new(4_920_350)),
            after: Duration::from_secs(90),
        };
        supervisor.spawn(Task::Read { job: "validators" }, async { Err(lost.into()) });
        supervisor.spawn(Task::Write { job: "validators" }, async move {
            token.cancelled().await;
            Ok(())
        });

        supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT).await.unwrap_err();

        assert_eq!(
            lines.written(),
            [json!({
                "level": "ERROR",
                "task": "read",
                "worker": "validators",
                "error": "state_call at block 4920350 timed out after 90s",
                "message": "the read stage of validators failed, and every task stops",
            })]
        );
    }

    #[tokio::test]
    async fn an_error_after_the_first_is_a_warning() {
        let (lines, _recording) = Lines::record();
        let token = CancellationToken::new();
        let mut supervisor = Supervisor::new(token.clone());
        supervisor.spawn(PRICES, async { Err(not_found(7)) });
        supervisor.spawn(Task::HeadTracker, async move {
            token.cancelled().await;
            Err(not_found(8))
        });

        supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT).await.unwrap_err();

        assert_eq!(
            lines.written(),
            [
                json!({
                    "level": "ERROR",
                    "task": "read",
                    "worker": "prices",
                    "error": "chain_getBlockHash at block 7: the node does not have the block yet",
                    "message": "the read stage of prices failed, and every task stops",
                }),
                json!({
                    "level": "WARN",
                    "task": "head",
                    "worker": "head",
                    "error": "chain_getBlockHash at block 8: the node does not have the block yet",
                    "message": "the head tracker failed while every task stops",
                }),
            ]
        );
    }
}
