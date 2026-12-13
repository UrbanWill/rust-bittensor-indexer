//! Values in `INTEGER`, `BIGINT`, `NUMERIC(39,0)`, and account `BYTEA` columns.

use crate::StoreError;
use bigdecimal::{BigDecimal, Signed, ToPrimitive};
use bt_domain::{Alpha, BlockNumber, Rao, RaoSum, SpecVersion, Take};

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
    <[u8; 32]>::try_from(value).map_err(|err| {
        StoreError::from(sqlx::Error::ColumnDecode {
            index: column.to_owned(),
            source: Box::new(err),
        })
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
