//! Values in `INTEGER`, `BIGINT`, `NUMERIC(39,0)`, and account `BYTEA` columns.

use crate::StoreError;
use bigdecimal::{BigDecimal, Signed, ToPrimitive};
use bt_domain::{BlockNumber, SpecVersion};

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

pub(crate) fn amount_to_column(column: &'static str, n: u64) -> Result<i64, StoreError> {
    fit(column, n)
}

pub(crate) fn amount_from_column(column: &'static str, value: i64) -> Result<u64, StoreError> {
    fit(column, value)
}

pub(crate) fn u128_from_column(
    column: &'static str,
    value: &BigDecimal,
) -> Result<u128, StoreError> {
    value
        .is_integer()
        .then(|| value.to_u128())
        .flatten()
        .ok_or_else(|| overflow(column, value))
}

pub(crate) fn i128_from_column(
    column: &'static str,
    value: &BigDecimal,
) -> Result<i128, StoreError> {
    value
        .is_integer()
        .then(|| value.to_i128())
        .flatten()
        .ok_or_else(|| overflow(column, value))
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
