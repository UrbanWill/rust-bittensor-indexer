//! The `validator` and `validator_subnet` rows: the newest validator snapshot.

use crate::column::{
    account_from_column, amount_from_column, amount_to_column, block_from_column, block_to_column,
    fit, u128_from_column,
};
use crate::{Store, StoreError, wrote};
use bigdecimal::BigDecimal;
use bt_domain::{
    BlockNumber, Coldkey, Hotkey, NetUid, ValidatorRow, ValidatorSubnetRow, Validators,
};
use sqlx::PgTransaction;

const HOTKEY: &str = "validator.hotkey";
const OWNER_COLDKEY: &str = "validator.owner_coldkey";
const TAKE: &str = "validator.take";
const GLOBAL_WEIGHTED_STAKE: &str = "validator.global_weighted_stake";
const GLOBAL_NOMINATORS: &str = "validator.global_nominators";
const ACTIVE_SUBNETS: &str = "validator.active_subnets";
const SNAPSHOT_BLOCK: &str = "validator.snapshot_block";
const SUBNET_HOTKEY: &str = "validator_subnet.hotkey";
const NETUID: &str = "validator_subnet.netuid";
const ALPHA_STAKE: &str = "validator_subnet.alpha_stake";
const SUBNET_SNAPSHOT_BLOCK: &str = "validator_subnet.snapshot_block";

/// Replaces every `validator` and `validator_subnet` row with the snapshot of `v`, in the
/// caller's transaction. A reader sees the old set until the caller commits.
///
/// Each validator with a stake above 0 gets its `rank` in the same statement that inserts it:
/// its position from 1 by `global_weighted_stake`, the largest first, and equal ones by hotkey.
pub async fn replace_validators(
    tx: &mut PgTransaction<'_>,
    v: &Validators,
) -> Result<(), StoreError> {
    let block = block_to_column(SNAPSHOT_BLOCK, v.state.at.number)?;
    let rows = validator_columns(&v.snapshot.rows)?;
    let subnets = subnet_columns(&v.snapshot.subnets)?;

    sqlx::query!("DELETE FROM validator_subnet")
        .execute(&mut **tx)
        .await?;
    sqlx::query!("DELETE FROM validator")
        .execute(&mut **tx)
        .await?;
    sqlx::query!(
        "INSERT INTO validator \
             (hotkey, owner_coldkey, name, take, global_weighted_stake, global_nominators, \
              active_subnets, snapshot_block, rank) \
         SELECT u.*, $8, \
             CASE WHEN u.stake > 0 THEN \
                 row_number() OVER (ORDER BY (u.stake > 0) DESC, u.stake DESC, u.hotkey) \
             END \
         FROM UNNEST( \
             $1::bytea[], $2::bytea[], $3::text[], $4::integer[], $5::numeric[], \
             $6::integer[], $7::integer[]) \
             AS u(hotkey, owner_coldkey, name, take, stake, nominators, active_subnets)",
        &rows.hotkey,
        &rows.owner_coldkey as _,
        &rows.name as _,
        &rows.take,
        &rows.global_weighted_stake,
        &rows.global_nominators,
        &rows.active_subnets,
        block,
    )
    .execute(&mut **tx)
    .await
    .map(wrote("validator"))?;
    sqlx::query!(
        "INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, snapshot_block) \
         SELECT *, $4 FROM UNNEST($1::bytea[], $2::integer[], $3::bigint[])",
        &subnets.hotkey,
        &subnets.netuid,
        &subnets.alpha_stake,
        block,
    )
    .execute(&mut **tx)
    .await
    .map(wrote("validator_subnet"))?;

    Ok(())
}

#[derive(Default)]
struct ValidatorCols {
    hotkey: Vec<Vec<u8>>,
    owner_coldkey: Vec<Option<Vec<u8>>>,
    name: Vec<Option<String>>,
    take: Vec<i32>,
    global_weighted_stake: Vec<BigDecimal>,
    global_nominators: Vec<i32>,
    active_subnets: Vec<i32>,
}

/// `UNNEST` pads a short array with NULL instead of failing, and `owner_coldkey` and `name` take
/// the NULL.
fn validator_columns(rows: &[ValidatorRow]) -> Result<ValidatorCols, StoreError> {
    let mut cols = ValidatorCols::default();
    for row in rows {
        cols.hotkey.push(row.hotkey.bytes().to_vec());
        cols.owner_coldkey
            .push(row.owner.map(|owner| owner.bytes().to_vec()));
        cols.name.push(row.name.clone());
        cols.take.push(i32::from(row.take));
        cols.global_weighted_stake
            .push(BigDecimal::from(row.global_weighted_stake));
        cols.global_nominators
            .push(fit(GLOBAL_NOMINATORS, row.global_nominators)?);
        cols.active_subnets
            .push(fit(ACTIVE_SUBNETS, row.active_subnets)?);
    }

    let len = cols.hotkey.len();
    assert!(
        [
            cols.owner_coldkey.len(),
            cols.name.len(),
            cols.take.len(),
            cols.global_weighted_stake.len(),
            cols.global_nominators.len(),
            cols.active_subnets.len(),
        ]
        .iter()
        .all(|&n| n == len),
        "validator column arrays differ in length"
    );

    Ok(cols)
}

#[derive(Default)]
struct SubnetCols {
    hotkey: Vec<Vec<u8>>,
    netuid: Vec<i32>,
    alpha_stake: Vec<i64>,
}

/// `UNNEST` pads a short array with NULL instead of failing.
fn subnet_columns(rows: &[ValidatorSubnetRow]) -> Result<SubnetCols, StoreError> {
    let mut cols = SubnetCols::default();
    for row in rows {
        cols.hotkey.push(row.hotkey.bytes().to_vec());
        cols.netuid.push(i32::from(row.netuid.get()));
        cols.alpha_stake
            .push(amount_to_column(ALPHA_STAKE, row.alpha_stake)?);
    }

    let len = cols.hotkey.len();
    assert!(
        [cols.netuid.len(), cols.alpha_stake.len()]
            .iter()
            .all(|&n| n == len),
        "validator_subnet column arrays differ in length"
    );

    Ok(cols)
}

impl Store {
    /// Reads every `validator` row with its snapshot block, sorted by hotkey.
    pub async fn validators(&self) -> Result<Vec<(BlockNumber, ValidatorRow)>, StoreError> {
        let rows = sqlx::query!(
            "SELECT hotkey, owner_coldkey, name, take, global_weighted_stake, global_nominators, \
                 active_subnets, snapshot_block \
             FROM validator ORDER BY hotkey",
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                let owner = r
                    .owner_coldkey
                    .map(|owner| account_from_column(OWNER_COLDKEY, &owner).map(Coldkey::new))
                    .transpose()?;
                let row = ValidatorRow {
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
                };
                Ok((block_from_column(SNAPSHOT_BLOCK, r.snapshot_block)?, row))
            })
            .collect()
    }

    /// Reads every `validator_subnet` row with its snapshot block, sorted by hotkey, then by
    /// netuid.
    pub async fn validator_subnets(
        &self,
    ) -> Result<Vec<(BlockNumber, ValidatorSubnetRow)>, StoreError> {
        let rows = sqlx::query!(
            "SELECT hotkey, netuid, alpha_stake, snapshot_block \
             FROM validator_subnet ORDER BY hotkey, netuid",
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                let row = ValidatorSubnetRow {
                    hotkey: Hotkey::new(account_from_column(SUBNET_HOTKEY, &r.hotkey)?),
                    netuid: NetUid::new(fit(NETUID, r.netuid)?),
                    alpha_stake: amount_from_column(ALPHA_STAKE, r.alpha_stake)?,
                };
                Ok((
                    block_from_column(SUBNET_SNAPSHOT_BLOCK, r.snapshot_block)?,
                    row,
                ))
            })
            .collect()
    }
}
