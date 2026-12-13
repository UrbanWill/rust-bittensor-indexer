//! The `validator` rows of `GET /v1/validators` and `GET /v1/validators/{hotkey}`.

use crate::column::{
    account_from_column, fit, rao_sum_from_column, rao_sum_to_column, take_from_column,
};
use crate::queries::Page;
use crate::{Store, StoreError};
use bigdecimal::BigDecimal;
use bt_domain::{Coldkey, Hotkey, RaoSum, ValidatorRow};

const HOTKEY: &str = "validator.hotkey";
const OWNER_COLDKEY: &str = "validator.owner_coldkey";
const TAKE: &str = "validator.take";
const WEIGHTED_STAKE: &str = "validator.weighted_stake";
const NOMINATORS: &str = "validator.nominators";
const ACTIVE_SUBNETS: &str = "validator.active_subnets";
const RANK: &str = "validator.rank";

/// A validator with the rank its snapshot gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankedValidator {
    /// The position from 1 among the validators with a `weighted_stake` above 0, the
    /// largest first, and equal ones by hotkey. `None` for a stake of 0.
    pub rank: Option<u32>,
    /// The validator.
    pub row: ValidatorRow,
}

struct ValidatorRecord {
    hotkey: Vec<u8>,
    owner_coldkey: Option<Vec<u8>>,
    name: Option<String>,
    take: i32,
    weighted_stake: BigDecimal,
    nominators: i32,
    active_subnets: i32,
    rank: Option<i32>,
}

impl TryFrom<ValidatorRecord> for RankedValidator {
    type Error = StoreError;

    fn try_from(r: ValidatorRecord) -> Result<RankedValidator, StoreError> {
        let owner = r
            .owner_coldkey
            .map(|owner| account_from_column(OWNER_COLDKEY, &owner).map(Coldkey::new))
            .transpose()?;

        Ok(RankedValidator {
            rank: r.rank.map(|rank| fit(RANK, rank)).transpose()?,
            row: ValidatorRow {
                hotkey: Hotkey::new(account_from_column(HOTKEY, &r.hotkey)?),
                owner,
                name: r.name,
                take: take_from_column(TAKE, r.take)?,
                weighted_stake: rao_sum_from_column(WEIGHTED_STAKE, &r.weighted_stake)?,
                nominators: fit(NOMINATORS, r.nominators)?,
                active_subnets: fit(ACTIVE_SUBNETS, r.active_subnets)?,
            },
        })
    }
}

impl Store {
    /// Reads the ranked validators of `page` whose `weighted_stake` is `min_stake` or
    /// more, by rank. `page.after` is the rank the page comes after.
    ///
    /// The `validators` job writes a snapshot in one transaction, and one statement reads the
    /// page through the index of `validator_rank_key`, so the rows all come from one snapshot. A rank
    /// follows the stake, so the rows that pass `min_stake` are the first ranks.
    pub async fn staked_validators(
        &self,
        page: Page<u32>,
        min_stake: RaoSum,
    ) -> Result<Vec<RankedValidator>, StoreError> {
        let after = page
            .after
            .map_or(0, |rank| i32::try_from(rank).unwrap_or(i32::MAX));
        let rows = sqlx::query_as!(
            ValidatorRecord,
            "SELECT hotkey, owner_coldkey, name, take, weighted_stake, nominators, \
                 active_subnets, rank \
             FROM validator WHERE rank > $1 AND weighted_stake >= $2 \
             ORDER BY rank LIMIT $3",
            after,
            rao_sum_to_column(min_stake),
            i64::from(page.limit),
        )
        .fetch_all(&mut *self.conn().await?)
        .await?;

        rows.into_iter().map(RankedValidator::try_from).collect()
    }

    /// Reads the validator `hotkey`, with a stake of 0 or more. `None` when the newest snapshot
    /// has no such validator.
    pub async fn validator(&self, hotkey: Hotkey) -> Result<Option<RankedValidator>, StoreError> {
        let row = sqlx::query_as!(
            ValidatorRecord,
            "SELECT hotkey, owner_coldkey, name, take, weighted_stake, nominators, \
                 active_subnets, rank \
             FROM validator WHERE hotkey = $1",
            hotkey.bytes().as_slice(),
        )
        .fetch_optional(&mut *self.conn().await?)
        .await?;

        row.map(RankedValidator::try_from).transpose()
    }
}
