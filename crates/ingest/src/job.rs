//! The trait every job implements, and the message its read stage sends its writer.

use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{BlockNumber, BlockRef, Keeps, Schedule, Timestamp};
use bt_store::StoreError;
use sqlx::PgTransaction;
use std::future::Future;

/// One indexing job: what it reads from a block and how it writes a batch of blocks.
pub trait Job: Send + Sync + 'static {
    /// The worker name in `checkpoint`.
    const NAME: &'static str;
    /// What `read` returns for one block. `Sync`, because a writer holds `&[Rows]` across `write`.
    type Rows: Send + Sync + 'static;

    /// The hypertables that hold the job's history, each with a retention policy. A start that
    /// reaches back further than the shortest policy keeps is refused. After each commit the
    /// writer drops the chunks of each that its policy's age leaves behind the chain time of
    /// the commit.
    const HISTORY_TABLES: &'static [&'static str] = &[];

    /// The blocks the job reads.
    fn schedule(&self) -> Schedule;

    /// Whether the job keeps a history of every block it reads, or its newest snapshot alone.
    fn keeps(&self) -> Keeps;

    /// Reads the job's rows at `at`.
    fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> impl Future<Output = Result<Self::Rows, ChainError>> + Send;

    /// The block `rows` came from, and its chain time. The writer takes both from here, so a
    /// block's number travels once, in its rows.
    fn block(rows: &Self::Rows) -> (BlockNumber, Timestamp);

    /// Writes a batch of blocks' rows in the caller's transaction. The caller commits, and has
    /// moved the job's checkpoint row to the batch's last block before the call.
    fn write(
        &self,
        tx: &mut PgTransaction<'_>,
        batch: &[Self::Rows],
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
}

/// What a job's read stage sends its writer.
pub enum ToWriter<R> {
    /// One block's rows. Blocks arrive in order.
    Rows(R),
    /// Every block of the range was sent. A channel that closes without it stopped early.
    End,
}
