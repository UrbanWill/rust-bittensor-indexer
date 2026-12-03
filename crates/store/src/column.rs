//! Values in `INTEGER` and `BIGINT` columns.

use crate::StoreError;
use bt_domain::BlockNumber;

pub(crate) fn block_to_column(column: &'static str, n: BlockNumber) -> Result<i32, StoreError> {
    i32::try_from(n.get()).map_err(|_| StoreError::Overflow {
        column,
        value: i128::from(n.get()),
    })
}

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

pub(crate) fn amount_to_column(column: &'static str, n: u64) -> Result<i64, StoreError> {
    i64::try_from(n).map_err(|_| StoreError::Overflow {
        column,
        value: i128::from(n),
    })
}
