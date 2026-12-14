use crate::StoreError;
use bigdecimal::{BigDecimal, Signed, ToPrimitive};
use bt_domain::{Alpha, BlockNumber, Rao, RaoSum, SpecVersion, Take, ToF64};
use sqlx::postgres::PgQueryResult;

pub(crate) mod basket_snapshot {
    pub(crate) const BLOCK_NUMBER: &str = "basket_snapshot.block_number";
    pub(crate) const COUNT: &str = "basket_snapshot.count";
    pub(crate) const HOTKEY: &str = "basket_snapshot.hotkey";
    pub(crate) const NAV_TAO: &str = "basket_snapshot.nav_tao";
}

pub(crate) mod chain_head {
    pub(crate) const FINALIZED_BLOCK: &str = "chain_head.finalized_block";
}

pub(crate) mod checkpoint {
    pub(crate) const LAST_BLOCK: &str = "checkpoint.last_block";
    pub(crate) const START_BLOCK: &str = "checkpoint.start_block";
    pub(crate) const START_SETTING: &str = "checkpoint.start_setting";
    pub(crate) const TARGET_BLOCK: &str = "checkpoint.target_block";
}

pub(crate) mod epoch_dividend {
    pub(crate) const BLOCK_NUMBER: &str = "epoch_dividend.block_number";
    pub(crate) const DIVIDEND: &str = "epoch_dividend.dividend";
    pub(crate) const STAKE_AT_EPOCH: &str = "epoch_dividend.stake_at_epoch";
}

pub(crate) mod runtime_version {
    pub(crate) const FIRST_BLOCK: &str = "runtime_version.first_block";
    pub(crate) const SPEC_VERSION: &str = "runtime_version.spec_version";
}

pub(crate) mod stake_yield {
    pub(crate) const EPOCHS: &str = "stake_yield.epochs";
}

pub(crate) mod subnet {
    pub(crate) const REGISTERED_BLOCK: &str = "subnet.registered_block";
    pub(crate) const SEEN_BLOCK: &str = "subnet.seen_block";
}

pub(crate) mod subnet_epoch {
    pub(crate) const BLOCK_NUMBER: &str = "subnet_epoch.block_number";
}

pub(crate) mod subnet_identity {
    pub(crate) const NETUID: &str = "subnet_identity.netuid";
    pub(crate) const UPDATED_BLOCK: &str = "subnet_identity.updated_block";
}

pub(crate) mod subnet_price {
    pub(crate) const ALPHA_OUT: &str = "subnet_price.alpha_out";
    pub(crate) const ALPHA_RESERVE: &str = "subnet_price.alpha_reserve";
    pub(crate) const BLOCK_NUMBER: &str = "subnet_price.block_number";
    pub(crate) const LIFETIME_VOLUME: &str = "subnet_price.lifetime_volume";
    pub(crate) const NETUID: &str = "subnet_price.netuid";
    pub(crate) const PRICE: &str = "subnet_price.price";
    pub(crate) const TAO_RESERVE: &str = "subnet_price.tao_reserve";
}

pub(crate) mod validator {
    pub(crate) const ACTIVE_SUBNETS: &str = "validator.active_subnets";
    pub(crate) const HOTKEY: &str = "validator.hotkey";
    pub(crate) const NOMINATORS: &str = "validator.nominators";
    pub(crate) const OWNER_COLDKEY: &str = "validator.owner_coldkey";
    pub(crate) const RANK: &str = "validator.rank";
    pub(crate) const TAKE: &str = "validator.take";
    pub(crate) const UPDATED_BLOCK: &str = "validator.updated_block";
    pub(crate) const WEIGHTED_STAKE: &str = "validator.weighted_stake";
}

pub(crate) mod validator_subnet {
    pub(crate) const ALPHA_STAKE: &str = "validator_subnet.alpha_stake";
    pub(crate) const HOTKEY: &str = "validator_subnet.hotkey";
    pub(crate) const NETUID: &str = "validator_subnet.netuid";
    pub(crate) const UPDATED_BLOCK: &str = "validator_subnet.updated_block";
}

pub(crate) mod yield_span {
    pub(crate) const EPOCHS: &str = "yield_span.epochs";
}

pub(crate) fn block_to_column(column: &'static str, n: BlockNumber) -> Result<i32, StoreError> {
    fit(column, n.get())
}

pub(crate) fn block_from_column(
    column: &'static str,
    value: i32,
) -> Result<BlockNumber, StoreError> {
    fit(column, value).map(BlockNumber::new)
}

pub(crate) fn spec_to_column(column: &'static str, spec: SpecVersion) -> Result<i32, StoreError> {
    fit(column, spec.get())
}

pub(crate) fn spec_from_column(
    column: &'static str,
    value: i32,
) -> Result<SpecVersion, StoreError> {
    fit(column, value).map(SpecVersion::new)
}

pub(crate) fn rao_to_column(column: &'static str, n: Rao) -> Result<i64, StoreError> {
    fit(column, n.get())
}

pub(crate) fn rao_from_column(column: &'static str, value: i64) -> Result<Rao, StoreError> {
    fit(column, value).map(Rao::new)
}

pub(crate) fn alpha_to_column(column: &'static str, n: Alpha) -> Result<i64, StoreError> {
    fit(column, n.get())
}

pub(crate) fn alpha_from_column(column: &'static str, value: i64) -> Result<Alpha, StoreError> {
    fit(column, value).map(Alpha::new)
}

pub(crate) fn rao_sum_to_column(n: RaoSum) -> BigDecimal {
    BigDecimal::from(n.get())
}

pub(crate) fn rao_sum_from_column(
    column: &'static str,
    value: &BigDecimal,
) -> Result<RaoSum, StoreError> {
    value
        .is_integer()
        .then(|| value.to_u128())
        .flatten()
        .map(RaoSum::new)
        .ok_or_else(|| overflow(column, value))
}

pub(crate) fn take_to_column(take: Take) -> i32 {
    i32::from(take.get())
}

pub(crate) fn take_from_column(column: &'static str, value: i32) -> Result<Take, StoreError> {
    fit(column, value).map(Take::new)
}

fn overflow(column: &'static str, value: &BigDecimal) -> StoreError {
    let clamped = if value.is_negative() {
        i128::MIN
    } else {
        i128::MAX
    };
    StoreError::Overflow {
        column,
        value: value.to_i128().unwrap_or(clamped),
    }
}

pub(crate) fn account_from_column(
    column: &'static str,
    value: &[u8],
) -> Result<[u8; 32], StoreError> {
    <[u8; 32]>::try_from(value).map_err(|err| decode_error(column, err))
}

pub(crate) fn decode_error(
    column: &'static str,
    err: impl std::error::Error + Send + Sync + 'static,
) -> StoreError {
    StoreError::from(sqlx::Error::ColumnDecode {
        index: column.to_owned(),
        source: Box::new(err),
    })
}

/// Converts `value` to the type on the other side of `column`, or names the column it does not fit.
pub(crate) fn fit<T, U>(column: &'static str, value: U) -> Result<T, StoreError>
where
    T: TryFrom<U>,
    U: Copy + Into<i128>,
{
    T::try_from(value).map_err(|_| StoreError::Overflow {
        column,
        value: value.into(),
    })
}

pub(crate) fn wrote(table: &'static str) -> impl Fn(PgQueryResult) {
    move |done| {
        metrics::histogram!("bt_batch_rows", "table" => table).record(done.rows_affected().to_f64())
    }
}
