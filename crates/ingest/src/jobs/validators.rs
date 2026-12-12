//! The `validators` job.

use crate::Job;
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{
    BlockRef, Keeps, Schedule, Start, Timestamp, VALIDATORS, Validators, validator_snapshot,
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
    const NAME: &'static str = VALIDATORS.0;
    type Rows = Validators;

    fn schedule(&self) -> Schedule {
        VALIDATORS.1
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
            secs = %format_args!("{:.1}", started.elapsed().as_secs_f64()),
            "read the validator snapshot"
        );

        Ok(Validators { state, snapshot })
    }

    fn block_ts(rows: &Validators) -> Timestamp {
        rows.state.ts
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
    use bt_domain::schedules;

    #[test]
    fn the_schedule_table_lists_the_job() {
        assert!(schedules().contains(&(ValidatorsJob::NAME, ValidatorsJob.schedule())));
    }
}
