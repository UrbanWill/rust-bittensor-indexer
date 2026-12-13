//! The write stage: the one task that commits a job's rows and its checkpoint, a batch of blocks
//! at a time.

use crate::error::stopped_by_cancel;
use crate::{Job, JobModes, RunnerError, ToWriter};
use bt_chain::{Retried, RetryPolicy, Retrying, retry_with_backoff};
use bt_domain::{
    BlockNumber, BlockState, Checkpoint, Ewma, Keeps, Mode, Schedule, Timestamp, ToF64, mode,
    progress,
};
use bt_store::{CheckpointUpdate, Store, StoreError, lock_checkpoint};
use std::mem;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::{mpsc, watch};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

/// When the writer commits: once a batch holds `blocks` blocks, or `max_wait` after its first
/// block arrived, whichever comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchSettings {
    /// The most blocks one transaction commits.
    pub blocks: NonZeroUsize,
    /// The longest a block waits in the batch before it commits.
    pub max_wait: Duration,
}

impl BatchSettings {
    /// The defaults of `ingest.backfill.batch_blocks` and `ingest.backfill.batch_max_wait`.
    pub const BACKFILL: BatchSettings = BatchSettings {
        blocks: NonZeroUsize::new(500).unwrap(),
        max_wait: Duration::from_secs(5),
    };

    /// The default of `ingest.live.batch_blocks`, with the live wait of 0, which is a constant
    /// and not a key. Each block commits as soon as it arrives.
    pub const LIVE: BatchSettings = BatchSettings {
        blocks: NonZeroUsize::MIN,
        max_wait: Duration::ZERO,
    };
}

/// The default of `ingest.commit_retry_for`.
pub const DEFAULT_COMMIT_RETRY_FOR: Duration = Duration::from_secs(2 * 60);

/// How a writer makes a failed commit again.
#[derive(Clone)]
pub struct CommitRetry {
    /// The waits between two attempts, and the time a commit may go without a success. The
    /// database decides how long that is, not the node, so it is not the policy of a node call.
    pub policy: RetryPolicy,
    /// The job's count of waits. The job's `Chain` holds the same one.
    pub retrying: Retrying,
}

/// The waits of a node call, with `give_up_after` as the time a commit may go without a success.
pub fn commit_policy(give_up_after: Duration) -> RetryPolicy {
    RetryPolicy {
        give_up_after,
        ..RetryPolicy::default()
    }
}

struct Batch<R> {
    first: Option<BlockNumber>,
    last: Option<BlockNumber>,
    rows: Vec<R>,
    deadline: Option<Instant>,
}

impl<R> Default for Batch<R> {
    fn default() -> Self {
        Batch {
            first: None,
            last: None,
            rows: Vec::new(),
            deadline: None,
        }
    }
}

impl<R> Batch<R> {
    fn push(&mut self, n: BlockNumber, rows: R, s: &BatchSettings) -> bool {
        if self.first.is_none() {
            self.first = Some(n);
            self.deadline = Some(Instant::now() + s.max_wait);
        }
        self.last = Some(n);
        self.rows.push(rows);

        self.rows.len() >= s.blocks.get()
    }

    fn take(&mut self) -> Option<(BlockNumber, BlockNumber, Vec<R>)> {
        self.deadline = None;
        let (Some(first), Some(last)) = (self.first.take(), self.last.take()) else {
            return None;
        };

        Some((first, last, mem::take(&mut self.rows)))
    }
}

enum Event<R> {
    Cancelled,
    Deadline,
    Rows(R),
    End,
    Closed,
}

/// The next thing the writer acts on. Once the writer has seen the cancel and drains its
/// channel, `draining` keeps the cancel from winning again.
async fn next_event<R>(
    rx: &mut mpsc::Receiver<ToWriter<R>>,
    deadline: Option<Instant>,
    token: &CancellationToken,
    draining: bool,
) -> Event<R> {
    tokio::select! {
        biased;
        () = token.cancelled(), if !draining => Event::Cancelled,
        // `select!` evaluates a disabled branch's expression too, so it must not unwrap.
        () = time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
            Event::Deadline
        }
        message = rx.recv() => match message {
            Some(ToWriter::Rows(rows)) => Event::Rows(rows),
            Some(ToWriter::End) => Event::End,
            None => Event::Closed,
        },
    }
}

const RATE_WINDOW: Duration = Duration::from_secs(60);

/// The shortest time between two `progress` lines of a job.
const PROGRESS_EVERY: Duration = Duration::from_secs(60);

/// When a job last logged its progress at `info`, and what it committed since.
#[derive(Default)]
struct ProgressLog {
    logged_at: Option<Instant>,
    blocks: u64,
    commits: u64,
}

/// Commits the blocks that arrive on `rx` in batches, in the order they arrive, until
/// `ToWriter::End` or until `token` is cancelled. Each batch commits its rows and the job's
/// checkpoint in one transaction, and the checkpoint's target is the newest head on `head` at
/// that time.
///
/// Each commit derives the job's mode with `mode`, from the batch's last block and that head,
/// and stores the job's rate. The settings that `modes` gives the mode bound the next batch, so
/// a switch takes effect there. A commit that changes the mode logs one `info` line,
/// `switched mode`, with the mode before and after it. The first batch of a run takes the mode
/// of the checkpoint's last block against the head when the first block arrives.
///
/// A commit that fails with a retryable error is made again as `retry` says, the whole batch in
/// a new transaction. Once the commit has gone `retry.policy.give_up_after` without a success,
/// the error is returned.
///
/// Each attempt first locks the job's checkpoint row and compares it with the batch's last
/// block. A row at that block means an earlier attempt committed the batch and its reply was
/// lost, so the attempt writes nothing and the commit succeeds. A row above that block means
/// another process writes the job, and the writer returns `StoreError::StaleCommit`, which stops
/// the process before the batch can put older rows over newer ones.
///
/// On a cancel it closes `rx`, takes every block already in it, commits them with the blocks it
/// holds, in batches as usual, and returns `Ok`. Every block that a read stage sent before the
/// cancel is committed, so the outcome does not depend on how far the writer had got through its
/// channel. A block whose read had not reached the channel is read again by the next run. A
/// commit that has begun always runs to its end, because `token` wakes the writer only while it
/// waits. A cancel during the wait between two attempts of a commit gives the batch up and
/// returns `Ok`, and the next run reads its blocks again.
///
/// A job that keeps a history must get every block its schedule selects after its checkpoint.
/// A block that passes one is `RunnerError::Skipped`, after the blocks before it are committed,
/// so the checkpoint never passes a scheduled block that has no rows. A snapshot job skips
/// blocks by design.
///
/// A channel that closes before `End` is `RunnerError::UpstreamClosed`, after every block that
/// arrived is committed, so a run never ends as a success with part of its range missing.
///
/// Each commit runs in an `info` span `batch`, logs one `debug` line, `committed a batch`, and
/// moves the job's progress metrics on from its checkpoint row, which must exist. The first
/// commit of a run, and then the first one `PROGRESS_EVERY` after the last, also logs one
/// `info` line, `progress`, so a job in live mode does not log a line per block. The time from taking
/// a batch to the end of its commit is recorded in `bt_pipeline_stage_busy_seconds{stage="write"}`,
/// and the time of the commit alone, retries included, in `bt_batch_commit_seconds`.
pub async fn write_stage<J: Job>(
    job: Arc<J>,
    store: Store,
    mut rx: mpsc::Receiver<ToWriter<J::Rows>>,
    head: watch::Receiver<Option<BlockState>>,
    modes: JobModes,
    retry: CommitRetry,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let (schedule, keeps) = (job.schedule(), job.keeps());
    let mut cp = store.checkpoint(J::NAME).await?;
    let mut taken = cp.last_block;
    let mut current: Option<Mode> = None;
    let mut rate = Ewma::new(RATE_WINDOW);
    let mut measured_from = Instant::now();
    let mut progress_log = ProgressLog::default();
    let mut held = Batch::default();
    let mut draining = false;
    loop {
        let ended = match next_event(&mut rx, held.deadline, &token, draining).await {
            Event::Rows(rows) => match skipped(keeps, schedule, taken, J::block(&rows).0) {
                Some(err) => Some(Err(err)),
                None => {
                    let (n, _) = J::block(&rows);
                    taken = taken.max(n);
                    let now_head = head
                        .borrow()
                        .map(|head| head.at.number)
                        .or(cp.target_block)
                        .unwrap_or(cp.last_block);
                    let mode_now =
                        *current.get_or_insert_with(|| mode(schedule, cp.last_block, now_head));
                    if !held.push(n, rows, &modes.settings(mode_now).batch) {
                        continue;
                    }
                    None
                }
            },
            Event::Deadline => None,
            Event::Cancelled => {
                // No block arrives after the close, so the drain ends.
                rx.close();
                draining = true;
                continue;
            }
            Event::End => Some(Ok(())),
            Event::Closed if draining => Some(Ok(())),
            Event::Closed => Some(Err(RunnerError::UpstreamClosed)),
        };
        let busy_from = Instant::now();
        if let Some((first, last, rows)) = held.take()
            && let (Some(oldest), Some(newest)) = (rows.first(), rows.last())
        {
            let target_block = head.borrow().map_or(last, |head| head.at.number);
            let (_, last_block_ts) = J::block(newest);
            let (_, first_block_ts) = J::block(oldest);
            let advanced = last.get().saturating_sub(cp.last_block.get());
            let now = Instant::now();
            let committed_mode = mode(schedule, last, target_block);
            let update = CheckpointUpdate {
                worker: J::NAME,
                last_block: last,
                last_block_ts,
                first_block_ts,
                target_block,
                blocks_per_sec: rate.record(advanced, now.duration_since(measured_from)),
            };
            measured_from = now;
            let span = tracing::info_span!(
                "batch",
                worker = J::NAME,
                from = first.get(),
                to = last.get()
            );
            let committing = Instant::now();
            let committed = commit_batch(&*job, &store, update, &rows, &retry, &token)
                .instrument(span)
                .await?;
            metrics::histogram!("bt_batch_commit_seconds", "worker" => J::NAME)
                .record(committing.elapsed());
            metrics::histogram!(
                "bt_pipeline_stage_busy_seconds", "worker" => J::NAME, "stage" => "write"
            )
            .record(busy_from.elapsed());
            match committed {
                Committed::Done => {
                    let was = current.replace(committed_mode);
                    let commit = Commit {
                        first,
                        advanced,
                        blocks: u64::try_from(rows.len()).unwrap_or(u64::MAX),
                        update: &update,
                        was,
                    };
                    report_commit(
                        &mut cp,
                        schedule,
                        &commit,
                        &mut progress_log,
                        Instant::now(),
                    );
                    drop_expired::<J>(&store, last_block_ts).await;
                }
                Committed::Stopped => return Ok(()),
            }
        }
        if let Some(ended) = ended {
            return ended;
        }
    }
}

/// Drops the chunks of the job's history that retention leaves behind `chain_time`, the time of
/// the block it committed last. A failure keeps the rows and logs a warning, and the next commit
/// tries again.
async fn drop_expired<J: Job>(store: &Store, chain_time: Timestamp) {
    if J::HISTORY_TABLES.is_empty() {
        return;
    }
    match store.drop_expired(J::HISTORY_TABLES, chain_time).await {
        Ok(0) => {}
        Ok(chunks) => tracing::info!(
            worker = J::NAME,
            chunks,
            chain_time = %chain_time.0,
            "dropped the chunks that retention leaves behind the job's chain time"
        ),
        Err(err) => tracing::warn!(
            worker = J::NAME,
            error = ?err,
            "cannot drop the chunks that retention leaves behind, and keeps them until the next \
             commit"
        ),
    }
}

/// The error for block `n` arriving after block `taken`, when the job keeps a history and its
/// schedule selects a block between them. A block at or below `taken` goes on to the commit,
/// which compares it with the stored checkpoint.
fn skipped(
    keeps: Keeps,
    schedule: Schedule,
    taken: BlockNumber,
    n: BlockNumber,
) -> Option<RunnerError> {
    let due = schedule.next_after(taken)?;
    (keeps == Keeps::History && n > due).then_some(RunnerError::Skipped { block: n, due })
}

enum Committed {
    Done,
    Stopped,
}

async fn commit_batch<J: Job>(
    job: &J,
    store: &Store,
    cp: CheckpointUpdate,
    batch: &[J::Rows],
    retry: &CommitRetry,
    token: &CancellationToken,
) -> Result<Committed, RunnerError> {
    let attempt = || async {
        let mut tx = store.begin().await?;
        let Some(locked) = lock_checkpoint(&mut tx, cp).await? else {
            return tx.rollback().await.map_err(StoreError::from);
        };
        // The checkpoint moves first, so that `write` can read where the job's history ends.
        locked.advance(&mut tx).await?;
        job.write(&mut tx, batch).await?;
        tx.commit().await.map_err(StoreError::from)
    };
    let traced = || attempt().instrument(tracing::info_span!("write_batch", blocks = batch.len()));
    let retried = Retried {
        retrying: &retry.retrying,
        operation: "commit",
        block: Some(cp.last_block),
    };
    match retry_with_backoff(&retry.policy, token, &retried, traced).await {
        Ok(()) => Ok(Committed::Done),
        Err(err) if stopped_by_cancel(&err, token) => Ok(Committed::Stopped),
        Err(err) => Err(err.into()),
    }
}

/// Sets the job's progress metrics from its row `cp`, with `mode` as the mode it is in.
pub(crate) fn report_start(worker: &'static str, cp: &Checkpoint, mode: Mode) {
    metrics::gauge!("bt_start_block", "worker" => worker).set(cp.start_block.get());
    metrics::gauge!("bt_checkpoint_block", "worker" => worker).set(cp.last_block.get());
    report_mode(worker, mode);
    let updated_at = cp.updated_at.0.timestamp_micros().to_f64() / 1e6;
    metrics::gauge!("bt_last_commit_timestamp_seconds", "worker" => worker).set(updated_at);
}

fn report_mode(worker: &'static str, current: Mode) {
    for mode in [Mode::Backfill, Mode::Live] {
        let is_current = if mode == current { 1.0 } else { 0.0 };
        metrics::gauge!("bt_worker_mode", "worker" => worker, "mode" => mode.as_str())
            .set(is_current);
    }
}

/// What one commit wrote: its first block, the blocks it moved the checkpoint on by, the blocks
/// it holds rows of, the row it stored, and the mode the job was in before it.
struct Commit<'a> {
    first: BlockNumber,
    advanced: u32,
    blocks: u64,
    update: &'a CheckpointUpdate,
    was: Option<Mode>,
}

fn report_commit(
    cp: &mut Checkpoint,
    schedule: Schedule,
    commit: &Commit<'_>,
    log: &mut ProgressLog,
    now: Instant,
) {
    let Commit {
        first,
        advanced,
        blocks,
        update: committed,
        was,
    } = *commit;
    let worker = committed.worker;
    cp.last_block = cp.last_block.max(committed.last_block);
    cp.target_block = Some(committed.target_block);
    cp.last_block_ts = Some(committed.last_block_ts);
    cp.blocks_per_sec = committed.blocks_per_sec;
    let p = progress(cp, schedule, committed.target_block);
    if let Some(was) = was.filter(|&was| was != p.mode) {
        tracing::info!(
            worker = %worker,
            was = %was,
            mode = %p.mode,
            block = committed.last_block.get(),
            "switched mode"
        );
    }
    report_mode(worker, p.mode);
    let (block, head) = (committed.last_block.get(), committed.target_block.get());
    let blocks_per_sec = f64::from(cp.blocks_per_sec);
    let eta_seconds = p.eta_secs();
    tracing::debug!(
        worker,
        mode = %p.mode,
        first_block = first.get(),
        block,
        head,
        lag = p.lag,
        blocks_per_sec,
        eta_seconds,
        "committed a batch"
    );
    log.blocks = log.blocks.saturating_add(u64::from(advanced));
    log.commits = log.commits.saturating_add(1);
    if log
        .logged_at
        .is_none_or(|at| now.duration_since(at) >= PROGRESS_EVERY)
    {
        tracing::info!(
            worker,
            mode = %p.mode,
            block,
            head,
            lag = p.lag,
            blocks_per_sec,
            eta_seconds,
            blocks = log.blocks,
            commits = log.commits,
            "progress"
        );
        *log = ProgressLog {
            logged_at: Some(now),
            ..ProgressLog::default()
        };
    }

    metrics::gauge!("bt_checkpoint_block", "worker" => worker).set(cp.last_block.get());
    metrics::gauge!("bt_lag_blocks", "worker" => worker).set(p.lag);
    metrics::counter!("bt_blocks_advanced_total", "worker" => worker)
        .increment(u64::from(advanced));
    metrics::counter!("bt_blocks_committed_total", "worker" => worker).increment(blocks);
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    metrics::gauge!("bt_last_commit_timestamp_seconds", "worker" => worker).set(now);
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use serde_json::{Value, json};
    use std::io;
    use std::sync::Mutex;
    use tracing_subscriber::fmt::MakeWriter;

    /// The JSON log lines, `debug` included, written while it is this thread's default
    /// subscriber.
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
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(lines.clone())
                .finish();
            // With a second dispatcher alive, tracing asks each one whether a callsite is on.
            let second = tracing::Dispatch::new(tracing_subscriber::registry());
            let default = tracing::subscriber::set_default(subscriber);
            (lines, (default, second))
        }

        fn written(&self) -> Vec<Value> {
            let bytes = self.0.lock().unwrap().clone();
            String::from_utf8(bytes)
                .unwrap()
                .lines()
                .map(|line| {
                    let mut line: Value = serde_json::from_str(line).unwrap();
                    let fields = line.as_object_mut().unwrap();
                    fields.remove("timestamp");
                    fields.remove("target");
                    line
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

    fn at(secs: i64) -> Timestamp {
        Timestamp(Utc.timestamp_opt(1_700_000_000 + secs, 0).unwrap())
    }

    /// A commit of `prices` that ends at `last` with the head at `head`.
    fn update(last: u32, head: u32) -> CheckpointUpdate {
        CheckpointUpdate {
            worker: "prices",
            last_block: block(last),
            last_block_ts: at(i64::from(last) * 12),
            first_block_ts: at(i64::from(last) * 12),
            target_block: block(head),
            blocks_per_sec: 2.0,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn each_commit_is_a_debug_line_and_the_progress_an_info_line_a_minute() {
        let (lines, _recording) = Lines::record();
        let mut cp = Checkpoint {
            worker: "prices".to_owned(),
            start: None,
            start_block: block(1),
            start_block_ts: None,
            last_block: block(99),
            last_block_ts: None,
            target_block: None,
            blocks_per_sec: 0.0,
            updated_at: at(0),
        };
        let mut log = ProgressLog::default();
        let start = Instant::now();
        let commits = [
            (100, 1_100, None, 0),
            (1_099, 1_100, Some(Mode::Backfill), 12),
            (1_100, 1_100, Some(Mode::Live), 61),
        ];

        for (last, head, was, secs) in commits {
            let update = update(last, head);
            let commit = Commit {
                first: block(last),
                advanced: last - cp.last_block.get(),
                blocks: 1,
                update: &update,
                was,
            };
            let now = start + Duration::from_secs(secs);
            report_commit(&mut cp, Schedule::EveryBlock, &commit, &mut log, now);
        }

        // A job in live mode has no ETA, and its lines no `eta_seconds`.
        let with_eta = |mut line: Value, eta: Option<u32>| {
            if let Some(eta) = eta {
                line["eta_seconds"] = json!(eta);
            }
            line
        };
        let committed = |first: u32, block: u32, mode: &str, lag: u32, eta: Option<u32>| {
            let line = json!({
                "level": "DEBUG", "message": "committed a batch", "worker": "prices",
                "mode": mode, "first_block": first, "block": block, "head": 1_100, "lag": lag,
                "blocks_per_sec": 2.0,
            });
            with_eta(line, eta)
        };
        let progress =
            |block: u32, mode: &str, lag: u32, eta: Option<u32>, blocks: u32, commits: u32| {
                let line = json!({
                    "level": "INFO", "message": "progress", "worker": "prices", "mode": mode,
                    "block": block, "head": 1_100, "lag": lag, "blocks_per_sec": 2.0,
                    "blocks": blocks, "commits": commits,
                });
                with_eta(line, eta)
            };
        assert_eq!(
            lines.written(),
            [
                committed(100, 100, "backfill", 1_000, Some(500)),
                progress(100, "backfill", 1_000, Some(500), 1, 1),
                json!({
                    "level": "INFO", "message": "switched mode", "worker": "prices",
                    "was": "backfill", "mode": "live", "block": 1_099,
                }),
                committed(1_099, 1_099, "live", 1, None),
                committed(1_100, 1_100, "live", 0, None),
                progress(1_100, "live", 0, None, 1_000, 2),
            ]
        );
    }

    fn block(n: u32) -> BlockNumber {
        BlockNumber::new(n)
    }

    #[tokio::test(start_paused = true)]
    async fn batch_flushes_at_count() {
        let s = BatchSettings {
            blocks: NonZeroUsize::new(3).unwrap(),
            max_wait: Duration::from_secs(3600),
        };
        let mut batch = Batch::default();

        let full: Vec<bool> = (1..=3).map(|n| batch.push(block(n), n, &s)).collect();
        assert_eq!(full, [false, false, true]);
        assert_eq!(batch.take(), Some((block(1), block(3), vec![1, 2, 3])));

        assert!(!batch.push(block(4), 4, &s));
        assert_eq!(batch.take(), Some((block(4), block(4), vec![4])));
    }

    #[tokio::test(start_paused = true)]
    async fn batch_flushes_at_deadline() {
        let s = BatchSettings::BACKFILL;
        let (tx, mut rx) = mpsc::channel(4);
        let token = CancellationToken::new();
        let mut batch = Batch::default();
        let start = Instant::now();

        tx.send(ToWriter::Rows(1)).await.unwrap();
        let Event::Rows(rows) = next_event(&mut rx, batch.deadline, &token, false).await else {
            panic!("block 1 did not arrive");
        };
        assert!(!batch.push(block(rows), rows, &s));
        time::sleep(Duration::from_secs(3)).await;
        tx.send(ToWriter::Rows(2)).await.unwrap();
        let Event::Rows(rows) = next_event(&mut rx, batch.deadline, &token, false).await else {
            panic!("block 2 did not arrive");
        };
        assert!(!batch.push(block(rows), rows, &s));

        assert!(matches!(
            next_event(&mut rx, batch.deadline, &token, false).await,
            Event::Deadline
        ));
        assert_eq!(start.elapsed(), Duration::from_secs(5));
        assert_eq!(batch.take(), Some((block(1), block(2), vec![1, 2])));
    }

    #[tokio::test(start_paused = true)]
    async fn batch_deadline_beats_a_busy_channel() {
        let s = BatchSettings::BACKFILL;
        let (tx, mut rx) = mpsc::channel(100);
        for n in 1..=100 {
            tx.try_send(ToWriter::Rows(n)).unwrap();
        }
        let token = CancellationToken::new();
        let mut batch = Batch::default();

        for n in 1..=100 {
            let Event::Rows(rows) = next_event(&mut rx, batch.deadline, &token, false).await else {
                panic!("block {n} did not arrive");
            };
            assert!(!batch.push(block(rows), rows, &s));
            time::advance(s.max_wait).await;
            assert!(
                matches!(
                    next_event(&mut rx, batch.deadline, &token, false).await,
                    Event::Deadline
                ),
                "block {n} waited past its deadline while the channel held more blocks"
            );
            assert_eq!(batch.take(), Some((block(n), block(n), vec![n])));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn batch_never_commits_empty() {
        let (tx, mut rx) = mpsc::channel::<ToWriter<u32>>(4);
        let token = CancellationToken::new();
        let mut batch = Batch::default();

        assert_eq!(batch.take(), None);
        assert!(!batch.push(block(1), 1, &BatchSettings::BACKFILL));
        assert_eq!(batch.take(), Some((block(1), block(1), vec![1])));
        assert_eq!(batch.take(), None);

        let idle = time::timeout(
            Duration::from_secs(3600),
            next_event(&mut rx, batch.deadline, &token, false),
        );
        assert!(idle.await.is_err(), "an empty batch has a deadline");
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_beats_a_due_deadline_and_a_waiting_block() {
        let s = BatchSettings::BACKFILL;
        let (tx, mut rx) = mpsc::channel(4);
        let token = CancellationToken::new();
        let mut batch = Batch::default();
        assert!(!batch.push(block(1), 1, &s));
        tx.try_send(ToWriter::Rows(2)).unwrap();
        time::advance(s.max_wait).await;

        token.cancel();

        assert!(matches!(
            next_event(&mut rx, batch.deadline, &token, false).await,
            Event::Cancelled
        ));
        assert_eq!(batch.take(), Some((block(1), block(1), vec![1])));
    }
}
