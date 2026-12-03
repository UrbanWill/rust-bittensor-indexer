//! Values in `INTEGER` and `BIGINT` columns.

use crate::StoreError;
use bt_domain::BlockNumber;

/// The `INTEGER` value of a block number. `column` names the column for the error.
pub(crate) fn block_to_column(column: &'static str, n: BlockNumber) -> Result<i32, StoreError> {
    i32::try_from(n.get()).map_err(|_| StoreError::Overflow {
        column,
        value: i128::from(n.get()),
    })
}

/// The block number of an `INTEGER` value. A negative value is an overflow.
pub(crate) fn block_from_column(
    column: &'static str,
    value: i32,
) -> Result<BlockNumber, StoreError> {
    u32::try_from(value)
        .map(BlockNumber::new)
        .map_err(|_| StoreError::Overflow {
            column,
            value: i128::from(value),
        })
}

/// The `BIGINT` value of an amount. `column` names the column for the error.
pub(crate) fn amount_to_column(column: &'static str, n: u64) -> Result<i64, StoreError> {
    i64::try_from(n).map_err(|_| StoreError::Overflow {
        column,
        value: i128::from(n),
    })
}
