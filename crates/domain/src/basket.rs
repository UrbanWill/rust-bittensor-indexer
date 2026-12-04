//! Validator baskets.

use crate::{Hotkey, Rao};

/// One validator's basket at a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BasketSnapshot {
    /// The validator.
    pub hotkey: Hotkey,
    /// The basket's net asset value in TAO.
    pub nav_tao: Rao,
    /// The shares root stakers own.
    pub shares: u64,
    /// The raw bits of the `I96F32` `BasketRate`. `None` when the executing spec does not declare it.
    pub rate_bits: Option<i128>,
}
