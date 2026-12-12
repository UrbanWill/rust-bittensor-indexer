//! The `validator` rows of `GET /v1/validators`.

use crate::column::{account_from_column, fit, u128_from_column};
use crate::{Store, StoreError};
use bt_domain::{Coldkey, Hotkey, ValidatorRow};

const HOTKEY: &str = "validator.hotkey";
const OWNER_COLDKEY: &str = "validator.owner_coldkey";
const TAKE: &str = "validator.take";
const GLOBAL_WEIGHTED_STAKE: &str = "validator.global_weighted_stake";
const GLOBAL_NOMINATORS: &str = "validator.global_nominators";
const ACTIVE_SUBNETS: &str = "validator.active_subnets";

impl Store {
    /// Reads the validators with a `global_weighted_stake` above 0, the largest first, and equal
    /// ones by hotkey.
    ///
    /// The `validators` job replaces the whole set in one transaction, and one statement reads
    /// it, so the rows all come from one snapshot.
    pub async fn staked_validators(&self) -> Result<Vec<ValidatorRow>, StoreError> {
        let rows = sqlx::query!(
            "SELECT hotkey, owner_coldkey, name, take, global_weighted_stake, global_nominators, \
                 active_subnets \
             FROM validator WHERE global_weighted_stake > 0 \
             ORDER BY global_weighted_stake DESC, hotkey",
        )
        .fetch_all(&mut *self.conn().await?)
        .await?;

        rows.into_iter()
            .map(|r| {
                let owner = r
                    .owner_coldkey
                    .map(|owner| account_from_column(OWNER_COLDKEY, &owner).map(Coldkey::new))
                    .transpose()?;
                Ok(ValidatorRow {
                    hotkey: Hotkey::new(account_from_column(HOTKEY, &r.hotkey)?),
                    owner,
                    name: r.name,
                    take: fit(TAKE, r.take)?,
                    global_weighted_stake: u128_from_column(
                        GLOBAL_WEIGHTED_STAKE,
                        &r.global_weighted_stake,
                    )?,
                    global_nominators: fit(GLOBAL_NOMINATORS, r.global_nominators)?,
                    active_subnets: fit(ACTIVE_SUBNETS, r.active_subnets)?,
                })
            })
            .collect()
    }
}
