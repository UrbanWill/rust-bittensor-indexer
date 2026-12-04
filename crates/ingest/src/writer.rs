//! The write stage: the one task that commits a job's rows and its checkpoint, a batch of blocks
//! at a time.

use crate::{Job, RunnerError, ToWriter};
use bt_chain::{RetryPolicy, retry_with_backoff};
use bt_domain::{BlockNumber, Disposition, HasDisposition, Head};
use bt_store::{CheckpointUpdate, Store, StoreError, commit_checkpoint};
use std::mem;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;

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

/// The blocks the writer holds and has not committed.
struct Batch<R> {
    first: Option<BlockNumber>,
    last: Option<BlockNumber>,
    rows: Vec<R>,
    /// When the batch commits however few blocks it holds. Set by the first block of an empty
    /// batch, and `None` while the batch is empty.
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
    /// Adds block `n`'s rows and returns true once the batch holds `s.blocks` blocks.
    fn push(&mut self, n: BlockNumber, rows: R, s: &BatchSettings) -> bool {
        if self.first.is_none() {
            self.first = Some(n);
            self.deadline = Some(Instant::now() + s.max_wait);
        }
        self.last = Some(n);
        self.rows.push(rows);

        self.rows.len() >= s.blocks.get()
    }

    /// Empties the batch and returns its first block, its last block, and its rows in block
    /// order. `None` when the batch holds no block.
    fn take(&mut self) -> Option<(BlockNumber, BlockNumber, Vec<R>)> {
        self.deadline = None;
        let (Some(first), Some(last)) = (self.first.take(), self.last.take()) else {
            return None;
        };

        Some((first, last, mem::take(&mut self.rows)))
    }
}

/// What the writer waits for.
enum Event<R> {
    /// The run is stopping.
    Cancelled,
    /// The batch's deadline passed.
    Deadline,
    /// A block's rows arrived.
    Rows(BlockNumber, R),
    /// The read stage sent every block of its range.
    End,
    /// The channel closed with no `End`.
    Closed,
}

/// Waits for `token` to be cancelled, for `deadline`, or for the next message on `rx`, whichever
/// comes first. With no deadline it waits for the other two only.
async fn next_event<R>(
    rx: &mut mpsc::Receiver<ToWriter<R>>,
    deadline: Option<Instant>,
    token: &CancellationToken,
) -> Event<R> {
    tokio::select! {
        // The cancel goes first, so a shutdown never waits for a channel to drain. The deadline
        // goes before the channel, so a channel that always holds a message cannot hold off a
        // commit.
        biased;
        () = token.cancelled() => Event::Cancelled,
        // `select!` evaluates a disabled branch's expression too, so it must not unwrap.
        () = time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
            Event::Deadline
        }
        message = rx.recv() => match message {
            Some(ToWriter::Rows(n, rows)) => Event::Rows(n, rows),
            Some(ToWriter::End) => Event::End,
            None => Event::Closed,
        },
    }
}

/// Commits the blocks that arrive on `rx` in batches that `batch` bounds, in the order they
/// arrive, until `ToWriter::End` or until `token` is cancelled. Each batch commits its rows and
/// the job's checkpoint in one transaction, and the checkpoint's target is the newest head on
/// `head` at that time.
///
/// A commit that fails with a retryable error is made again as `retry` says, the whole batch in
/// a new transaction. After the last attempt the error is returned.
///
/// On a cancel it commits the blocks it holds and returns `Ok`. The blocks still on `rx` are
/// dropped, and the next run reads them again. A commit that has begun always runs to its end,
/// because `token` wakes the writer only while it waits. A cancel during the wait between two
/// attempts of a commit gives the batch up and returns `Ok`, and the next run reads its blocks
/// again.
///
/// A channel that closes before `End` is `RunnerError::UpstreamClosed`, after every block that
/// arrived is committed, so a run never ends as a success with part of its range missing.
pub async fn write_stage<J: Job>(
    job: Arc<J>,
    store: Store,
    mut rx: mpsc::Receiver<ToWriter<J::Rows>>,
    head: watch::Receiver<Option<Head>>,
    batch: BatchSettings,
    retry: RetryPolicy,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let mut held = Batch::default();
    loop {
        let ended = match next_event(&mut rx, held.deadline, &token).await {
            Event::Rows(n, rows) => {
                if !held.push(n, rows, &batch) {
                    continue;
                }
                None
            }
            Event::Deadline => None,
            Event::End | Event::Cancelled => Some(Ok(())),
            Event::Closed => Some(Err(RunnerError::UpstreamClosed)),
        };
        if let Some((_first, last, rows)) = held.take() {
            match commit_batch(&*job, &store, last, &rows, &head, &retry, &token).await? {
                Committed::Done => {}
                Committed::Stopped => return Ok(()),
            }
        }
        if let Some(ended) = ended {
            return ended;
        }
    }
}

/// How `commit_batch` ended without an error.
enum Committed {
    /// The batch and its checkpoint are in the database.
    Done,
    /// The run was cancelled while the commit waited for its next attempt, and the batch was
    /// given up.
    Stopped,
}

/// Writes `batch` and moves the checkpoint to `last`, the batch's last block, in one
/// transaction, with the newest head on `head` as the checkpoint's target. An empty batch
/// begins no transaction.
///
/// An attempt that fails with a retryable error is made again as `retry` says, in a new
/// transaction. A retryable error after `token` was cancelled is `Committed::Stopped`, because
/// the writes are idempotent and the next run commits the batch. Any other error is returned,
/// so a run that is stopping still fails on an error no retry would cure.
async fn commit_batch<J: Job>(
    job: &J,
    store: &Store,
    last: BlockNumber,
    batch: &[J::Rows],
    head: &watch::Receiver<Option<Head>>,
    retry: &RetryPolicy,
    token: &CancellationToken,
) -> Result<Committed, RunnerError> {
    let Some(newest) = batch.last() else {
        return Ok(Committed::Done);
    };

    let attempt = || async {
        let mut tx = store.begin().await?;
        job.write(&mut tx, batch).await?;
        // With no head on the channel, the newest block known to be finalized is `last`.
        let target_block = head.borrow().map_or(last, |head| head.number);
        let cp = CheckpointUpdate {
            worker: J::NAME,
            last_block: last,
            last_block_ts: J::block_ts(newest),
            target_block,
            blocks_per_sec: 0.0,
        };
        commit_checkpoint(&mut tx, cp).await?;
        tx.commit().await.map_err(StoreError::from)
    };
    match retry_with_backoff(retry, token, attempt).await {
        Ok(()) => Ok(Committed::Done),
        Err(err) if err.disposition() == Disposition::Retry && token.is_cancelled() => {
            Ok(Committed::Stopped)
        }
        Err(err) => Err(err.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        tx.send(ToWriter::Rows(block(1), 1)).await.unwrap();
        let Event::Rows(n, rows) = next_event(&mut rx, batch.deadline, &token).await else {
            panic!("block 1 did not arrive");
        };
        assert!(!batch.push(n, rows, &s));
        time::sleep(Duration::from_secs(3)).await;
        tx.send(ToWriter::Rows(block(2), 2)).await.unwrap();
        let Event::Rows(n, rows) = next_event(&mut rx, batch.deadline, &token).await else {
            panic!("block 2 did not arrive");
        };
        assert!(!batch.push(n, rows, &s));

        assert!(matches!(
            next_event(&mut rx, batch.deadline, &token).await,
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
            tx.try_send(ToWriter::Rows(block(n), n)).unwrap();
        }
        let token = CancellationToken::new();
        let mut batch = Batch::default();

        for n in 1..=100 {
            let Event::Rows(at, rows) = next_event(&mut rx, batch.deadline, &token).await else {
                panic!("block {n} did not arrive");
            };
            assert!(!batch.push(at, rows, &s));
            time::advance(s.max_wait).await;
            assert!(
                matches!(
                    next_event(&mut rx, batch.deadline, &token).await,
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
            next_event(&mut rx, batch.deadline, &token),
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
        tx.try_send(ToWriter::Rows(block(2), 2)).unwrap();
        time::advance(s.max_wait).await;

        token.cancel();

        assert!(matches!(
            next_event(&mut rx, batch.deadline, &token).await,
            Event::Cancelled
        ));
        assert_eq!(batch.take(), Some((block(1), block(1), vec![1])));
    }
}
