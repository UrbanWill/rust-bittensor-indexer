//! The read stage: spawned block reads, returned in block order.

use crate::error::stopped_by_cancel;
use crate::{Job, JobModes, RunnerError, ToWriter};
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{BlockNumber, BlockRef, BlockState, Checkpoint, next_range};
use futures::{StreamExt, future, stream};
use std::ops::RangeInclusive;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use tracing::{Instrument, Span, field};

/// The blocks a read stage reads.
#[derive(Clone, Debug)]
pub struct ReadPlan {
    /// The job's checkpoint. The stage goes on from the block after it.
    pub from: Checkpoint,
    /// The last block to read. `None` follows the head with no end.
    pub until: Option<BlockNumber>,
}

/// Reads block `n` on a task of its own, so the read runs to its end even while nothing polls
/// the handle. Dropping the handle aborts the read. The read runs in a `debug` span `read` with
/// the job, the block, and the spec of the block's state.
///
/// `known` is block `n` when the caller holds it already, as the read stage holds the finalized
/// head. The read then asks the node for no hash. Without it the read looks the block up by its
/// number.
pub fn spawn_read<J: Job, S: BlockSource>(
    job: Arc<J>,
    chain: Arc<Chain<S>>,
    n: BlockNumber,
    known: Option<BlockRef>,
) -> AbortOnDropHandle<Result<J::Rows, ChainError>> {
    let span = tracing::debug_span!(
        "read",
        worker = J::NAME,
        block = n.get(),
        spec = field::Empty
    );
    let read = async move {
        let at = match known {
            Some(at) => at,
            None => chain.block_ref(n).await?,
        };
        Span::current().record("spec", at.spec.state.0);
        job.read(&chain, at).await
    };
    AbortOnDropHandle::new(tokio::spawn(read.instrument(span)))
}

/// Reads the blocks that `next_range` gives `job` after `plan.from`, range after range, each
/// built from the newest head on `head` once the range before it is read. So a job with a
/// history reads every block it schedules, and a `Latest` job skips to the newest one. It never
/// reads past the head, and sends the rows on `tx` in block order. After the last block of a
/// plan with an `until` it sends `ToWriter::End` and returns `Ok`.
///
/// The head block itself is read at the hash that `head` carries, which is the hash the node
/// finalized. Every block below it is looked up by number.
///
/// Each range is read with the `concurrency` that `modes` gives the mode the stage is in when
/// it builds the range. That mode comes from the last block the stage went through and the head
/// alone, so the stage shares no mode with the writer.
///
/// It sets `bt_job_concurrency{worker}` to each range's `concurrency`. It records each wait for
/// the next ordered read in `bt_pipeline_stage_busy_seconds{stage="read"}`, and each wait to send
/// a block to the writer in `bt_pipeline_send_wait_seconds{stage="read"}`, so the rate of each
/// sum is the fraction of the time the stage spends in that state.
///
/// A failed read returns its error, and a read that panicked is `RunnerError::ReadPanicked` at
/// its block. Both drop `tx` with no `End`. So do the three ways the stage stops early with `Ok`:
/// `token` is cancelled, the sender of `head` is gone, or the writer dropped its receiver. A read
/// that a cancel cut short in its retry wait is a cancel, and not a failed read.
pub async fn read_stage<J: Job, S: BlockSource>(
    job: Arc<J>,
    chain: Arc<Chain<S>>,
    mut head: watch::Receiver<Option<BlockState>>,
    plan: ReadPlan,
    modes: JobModes,
    tx: mpsc::Sender<ToWriter<J::Rows>>,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let (history, schedule) = (job.history(), job.schedule());
    let mut cp = plan.from;
    while plan.until.is_none_or(|until| cp.last_block < until) {
        let planned = |newest: BlockNumber| {
            let target = plan.until.map_or(newest, |until| until.min(newest));
            next_range(&cp, history, schedule, target)
        };
        let Some(Some((newest, range))) = token
            .run_until_cancelled(range_at(&mut head, planned))
            .await
        else {
            return Ok(());
        };
        let (first, target) = range.into_inner();
        cp.mode = cp
            .mode
            .next(schedule, cp.last_block, newest.number, modes.live_threshold);
        let concurrency = modes.settings(cp.mode).concurrency;
        report_concurrency(J::NAME, concurrency);
        let busy = metrics::histogram!(
            "bt_pipeline_stage_busy_seconds", "worker" => J::NAME, "stage" => "read"
        );
        let send_wait = metrics::histogram!(
            "bt_pipeline_send_wait_seconds", "worker" => J::NAME, "stage" => "read"
        );

        let mut reads = stream::iter(first.get()..=target.get())
            .map(BlockNumber::new)
            .filter(|&n| future::ready(schedule.selects(n)))
            .map(|n| {
                let known = (n == newest.number).then_some(newest);
                let read = spawn_read(Arc::clone(&job), Arc::clone(&chain), n, known);
                async move { (n, read.await) }
            })
            .buffered(concurrency.get());
        loop {
            let waited = Instant::now();
            let Some(read) = token.run_until_cancelled(reads.next()).await else {
                return Ok(());
            };
            busy.record(waited.elapsed());
            let Some((n, joined)) = read else { break };
            let rows = match joined {
                Ok(Ok(rows)) => rows,
                Ok(Err(err)) if stopped_by_cancel(&err, &token) => return Ok(()),
                Ok(Err(err)) => return Err(err.into()),
                Err(source) => return Err(RunnerError::ReadPanicked { block: n, source }),
            };
            let sending = Instant::now();
            let sent = token
                .run_until_cancelled(tx.send(ToWriter::Rows(n, rows)))
                .await;
            send_wait.record(sending.elapsed());
            match sent {
                Some(Ok(())) => {}
                None | Some(Err(_)) => return Ok(()),
            }
        }
        cp.last_block = target;
    }

    let _ = token.run_until_cancelled(tx.send(ToWriter::End)).await;
    Ok(())
}

/// Sets `bt_job_concurrency{worker}`, the blocks the job reads at once.
pub(crate) fn report_concurrency(worker: &'static str, concurrency: std::num::NonZeroUsize) {
    metrics::gauge!("bt_job_concurrency", "worker" => worker).set(concurrency.get() as f64);
}

/// Waits for a head that gives `planned` a range, and returns that head with the range.
async fn range_at(
    head: &mut watch::Receiver<Option<BlockState>>,
    planned: impl Fn(BlockNumber) -> Option<RangeInclusive<BlockNumber>>,
) -> Option<(BlockRef, RangeInclusive<BlockNumber>)> {
    let seen = head
        .wait_for(|head| head.is_some_and(|head| planned(head.at.number).is_some()))
        .await
        .ok()?;
    let newest = (*seen)?.at;

    planned(newest.number).map(|range| (newest, range))
}
