//! The `validators` job.

use crate::Job;
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{
    BlockNumber, BlockRef, JobName, Keeps, Schedule, Start, Timestamp, Validators,
    validator_snapshot,
};
use bt_store::{StoreError, replace_validators};
use sqlx::PgTransaction;
use std::time::Instant;

/// The newest validator snapshot: every delegate with stake, and its stake on each subnet.
#[derive(Clone, Copy, Debug, Default)]
pub struct ValidatorsJob;

impl ValidatorsJob {
    /// The default of `jobs.validators.start`, and the only start a snapshot job takes.
    pub const DEFAULT_START: Start = Start::Head;
}

impl Job for ValidatorsJob {
    const NAME: &'static str = JobName::Validators.as_str();
    type Rows = Validators;

    fn schedule(&self) -> Schedule {
        JobName::Validators.schedule()
    }

    fn keeps(&self) -> Keeps {
        Keeps::Snapshot
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<Validators, ChainError> {
        let (calls, started) = (chain.calls(), Instant::now());
        let state = chain.block_state(at).await?;
        let inputs = chain.validator_inputs(at).await?;
        let snapshot = validator_snapshot(&inputs)?;
        tracing::debug!(
            delegates = inputs.delegates.len(),
            rows = snapshot.rows.len(),
            calls = chain.calls().saturating_sub(calls),
            block = at.number.get(),
            seconds = started.elapsed().as_secs_f64(),
            "read the validator snapshot"
        );

        Ok(Validators { state, snapshot })
    }

    fn block(rows: &Validators) -> (BlockNumber, Timestamp) {
        (rows.state.at.number, rows.state.ts)
    }

    async fn write(
        &self,
        tx: &mut PgTransaction<'_>,
        batch: &[Validators],
    ) -> Result<(), StoreError> {
        match batch.last() {
            Some(newest) => replace_validators(tx, newest).await,
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_is_named_after_its_job_name() {
        assert_eq!(JobName::of(ValidatorsJob::NAME), Some(JobName::Validators));
    }
}
