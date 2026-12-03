//! Subnet alpha prices.

use crate::{NetUid, Rao};

/// One subnet's price and reserves at a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PricePoint {
    /// The subnet.
    pub netuid: NetUid,
    /// Rao per whole alpha.
    pub price: Rao,
    /// The TAO reserve.
    pub tao_reserve: Rao,
    /// The alpha reserve, in the smallest alpha unit.
    pub alpha_reserve: u64,
    /// The alpha held outside the pool.
    pub alpha_out: u64,
    /// The TAO that has traded through the subnet over its life.
    pub lifetime_volume: u128,
}

/// Where a block's prices came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PriceSource {
    /// Computed from the reserves in storage, before the swap runtime API.
    StorageMath,
    /// One `current_alpha_price` call per subnet.
    PerSubnetApi,
    /// One `current_alpha_price_all` call per block.
    AllSubnetsApi,
}

/// Computes `tao × 10^9 / alpha_in`, the price the runtime gave before the swap API.
///
/// A zero alpha reserve gives a price of 0, as the runtime does. Returns `None` when the
/// price does not fit `u64`.
pub fn storage_price(tao: Rao, alpha_in: u64) -> Option<Rao> {
    let scaled = u128::from(tao.get()).checked_mul(1_000_000_000)?;
    match scaled.checked_div(u128::from(alpha_in)) {
        Some(price) => u64::try_from(price).ok().map(Rao::new),
        None => Some(Rao::new(0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_price_zero_alpha_is_zero() {
        assert_eq!(storage_price(Rao::new(5), 0), Some(Rao::new(0)));
    }

    #[test]
    fn storage_price_divides_with_truncation() {
        assert_eq!(
            storage_price(Rao::new(2_000_000_000), 4_000_000_000),
            Some(Rao::new(500_000_000))
        );
        assert_eq!(
            storage_price(Rao::new(10), 3),
            Some(Rao::new(3_333_333_333))
        );
    }

    #[test]
    fn storage_price_overflow_is_none() {
        assert_eq!(storage_price(Rao::new(u64::MAX), 1), None);
    }
}
