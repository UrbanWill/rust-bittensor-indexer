//! Values in `INTEGER` and `BIGINT` columns.

use crate::StoreError;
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

/// Converts `value` to the type on the other side of `column`, or names the column it does not fit.
fn fit<T, U>(column: &'static str, value: U) -> Result<T, StoreError>
where
    T: TryFrom<U>,
    U: Copy + Into<i128>,
{
    T::try_from(value).map_err(|_| StoreError::Overflow {
        column,
        value: value.into(),
    })
}
