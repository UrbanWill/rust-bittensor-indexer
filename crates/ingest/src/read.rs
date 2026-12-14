//! The read stage: spawned block reads, returned in block order.

use crate::{Job, JobModes, RunnerError, ToWriter};
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{BlockNumber, BlockRef, Checkpoint, ToF64, mode, next_range};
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

pub(crate) fn spawn_read<J: Job, S: BlockSource>(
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

/// Reads the blocks `job` schedules after `plan.from`, never past the head on `head`, and sends
/// their rows on `tx` in block order. A snapshot job skips to the newest block.
///
/// After the last block of a plan with an `until` it sends `ToWriter::End` and returns `Ok`. A
/// failed read returns its error, and a panicked one is `RunnerError::ReadPanicked`. Those, a
/// cancel of `token`, a dropped `head` sender, and a dropped receiver drop `tx` with no `End`.
pub async fn read_stage<J: Job, S: BlockSource>(
    job: Arc<J>,
    chain: Arc<Chain<S>>,
    mut head: watch::Receiver<Option<BlockRef>>,
    plan: ReadPlan,
    modes: JobModes,
    tx: mpsc::Sender<ToWriter<J::Rows>>,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let (keeps, schedule) = (job.keeps(), job.schedule());
    let mut cp = plan.from;
    while plan.until.is_none_or(|until| cp.last_block < until) {
        let planned = |newest: BlockNumber| {
            let target = plan.until.map_or(newest, |until| until.min(newest));
            next_range(&cp, keeps, schedule, target)
        };
        let Some(Some((newest, range))) = token
            .run_until_cancelled(range_at(&mut head, planned))
            .await
        else {
            return Ok(());
        };
        let (first, target) = range.into_inner();
        let concurrency = modes
            .settings(mode(schedule, cp.last_block, newest.number))
            .concurrency;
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
                Ok(Err(ChainError::Cancelled(_))) => return Ok(()),
                Ok(Err(err)) => return Err(err.into()),
                Err(source) => return Err(RunnerError::ReadPanicked { block: n, source }),
            };
            let sending = Instant::now();
            let sent = token
                .run_until_cancelled(tx.send(ToWriter::Rows(rows)))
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

pub(crate) fn report_concurrency(worker: &'static str, concurrency: std::num::NonZeroUsize) {
    metrics::gauge!("bt_job_concurrency", "worker" => worker).set(concurrency.get().to_f64());
}

async fn range_at(
    head: &mut watch::Receiver<Option<BlockRef>>,
    planned: impl Fn(BlockNumber) -> Option<RangeInclusive<BlockNumber>>,
) -> Option<(BlockRef, RangeInclusive<BlockNumber>)> {
    let seen = head
        .wait_for(|head| head.is_some_and(|head| planned(head.number).is_some()))
        .await
        .ok()?;
    let newest = (*seen)?;

    planned(newest.number).map(|range| (newest, range))
}
