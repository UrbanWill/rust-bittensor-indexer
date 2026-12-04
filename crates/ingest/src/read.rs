//! The read stage: spawned block reads, returned in block order.

use crate::error::stopped_by_cancel;
use crate::{Job, RunnerError, ToWriter};
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{BlockNumber, Head};
use futures::{StreamExt, future, stream};
use std::num::NonZeroUsize;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use tracing::{Instrument, Span, field};

/// The blocks a read stage reads.
#[derive(Clone, Copy, Debug)]
pub struct ReadPlan {
    /// The first block to read, the one after the job's checkpoint.
    pub next: BlockNumber,
    /// The last block to read. `None` follows the head with no end.
    pub until: Option<BlockNumber>,
    /// The blocks read at once.
    pub concurrency: NonZeroUsize,
}

/// Reads block `n` on a task of its own, so the read runs to its end even while nothing polls
/// the handle. Dropping the handle aborts the read. The read runs in a `debug` span `read` with
/// the job, the block, and the spec of the block's state.
pub fn spawn_read<J: Job, S: BlockSource>(
    job: Arc<J>,
    chain: Arc<Chain<S>>,
    n: BlockNumber,
) -> AbortOnDropHandle<Result<J::Rows, ChainError>> {
    let span = tracing::debug_span!(
        "read",
        worker = J::NAME,
        block = n.get(),
        spec = field::Empty
    );
    let read = async move {
        let at = chain.block_ref(n).await?;
        Span::current().record("spec", at.spec.state.0);
        job.read(&chain, at).await
    };
    AbortOnDropHandle::new(tokio::spawn(read.instrument(span)))
}

/// Reads each block that `job` schedules from `plan.next` on, `plan.concurrency` at once, never
/// past the newest head on `head`, and sends the rows on `tx` in block order. After the last
/// block of a plan with an `until` it sends `ToWriter::End` and returns `Ok`.
///
/// A failed read returns its error, and a read that panicked is `RunnerError::ReadPanicked` at
/// its block. Both drop `tx` with no `End`. So do the three ways the stage stops early with `Ok`:
/// `token` is cancelled, the sender of `head` is gone, or the writer dropped its receiver. A read
/// that a cancel cut short in its retry wait is a cancel, and not a failed read.
pub async fn read_stage<J: Job, S: BlockSource>(
    job: Arc<J>,
    chain: Arc<Chain<S>>,
    mut head: watch::Receiver<Option<Head>>,
    plan: ReadPlan,
    tx: mpsc::Sender<ToWriter<J::Rows>>,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let schedule = job.schedule();
    let mut next = Some(plan.next);
    while let Some(from) = next.filter(|&n| plan.until.is_none_or(|until| n <= until)) {
        let Some(Some(newest)) = token.run_until_cancelled(head_from(&mut head, from)).await else {
            return Ok(());
        };
        let target = plan.until.map_or(newest, |until| until.min(newest));

        let mut reads = stream::iter(from.get()..=target.get())
            .map(BlockNumber::new)
            .filter(|&n| future::ready(schedule.selects(n)))
            .map(|n| {
                let read = spawn_read(Arc::clone(&job), Arc::clone(&chain), n);
                async move { (n, read.await) }
            })
            .buffered(plan.concurrency.get());
        loop {
            let Some(read) = token.run_until_cancelled(reads.next()).await else {
                return Ok(());
            };
            let Some((n, joined)) = read else { break };
            let rows = match joined {
                Ok(Ok(rows)) => rows,
                Ok(Err(err)) if stopped_by_cancel(&err, &token) => return Ok(()),
                Ok(Err(err)) => return Err(err.into()),
                Err(source) => return Err(RunnerError::ReadPanicked { block: n, source }),
            };
            match token
                .run_until_cancelled(tx.send(ToWriter::Rows(n, rows)))
                .await
            {
                Some(Ok(())) => {}
                None | Some(Err(_)) => return Ok(()),
            }
        }
        next = target.next();
    }

    let _ = token.run_until_cancelled(tx.send(ToWriter::End)).await;
    Ok(())
}

async fn head_from(
    head: &mut watch::Receiver<Option<Head>>,
    from: BlockNumber,
) -> Option<BlockNumber> {
    let seen = head
        .wait_for(|head| head.is_some_and(|head| head.number >= from))
        .await
        .ok()?;

    seen.map(|head| head.number)
}
