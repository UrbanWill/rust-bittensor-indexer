//! Amounts of TAO and of alpha, and the validator take.
//!
//! Each unit has its own type, so an amount of one unit cannot be added to, compared with, or
//! passed for an amount of another. A type has only the arithmetic the indexer needs, and a
//! conversion between units is a named function.
//!
//! ```compile_fail
//! use bt_domain::{Alpha, Rao};
//! let same = Rao::new(1) == Alpha::new(1);
//! ```
//!
//! ```compile_fail
//! use bt_domain::{Alpha, RaoSum};
//! let sum = RaoSum::new(1).checked_add(Alpha::new(1));
//! ```
//!
//! ```compile_fail
//! use bt_domain::Rao;
//! let sum = Rao::new(1) + Rao::new(1);
//! ```

use std::fmt;

/// An amount of TAO in rao, of which 10^9 make one TAO. A `u64` holds every balance, because
/// the supply of TAO is capped at 21 × 10^15 rao.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rao(u64);

impl Rao {
    /// Wraps an amount of rao.
    pub const fn new(n: u64) -> Self {
        Self(n)
    }

    /// Returns the amount.
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Rao {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// An amount in rao that a `u64` may not hold: a counter over a subnet's life, a sum over
/// subnets, or the value of an amount of alpha at a price.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RaoSum(u128);

impl RaoSum {
    /// Zero rao.
    pub const ZERO: RaoSum = RaoSum(0);

    /// Wraps an amount of rao.
    pub const fn new(n: u128) -> Self {
        Self(n)
    }

    /// Returns the amount.
    pub const fn get(self) -> u128 {
        self.0
    }

    /// The sum of both amounts, or `None` when it does not fit.
    pub const fn checked_add(self, other: RaoSum) -> Option<RaoSum> {
        match self.0.checked_add(other.0) {
            Some(sum) => Some(RaoSum(sum)),
            None => None,
        }
    }

    /// `self − other`, or `None` when `other` is larger.
    pub const fn checked_sub(self, other: RaoSum) -> Option<RaoSum> {
        match self.0.checked_sub(other.0) {
            Some(rest) => Some(RaoSum(rest)),
            None => None,
        }
    }
}

impl From<Rao> for RaoSum {
    fn from(rao: Rao) -> Self {
        RaoSum(u128::from(rao.0))
    }
}

impl fmt::Display for RaoSum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// An amount of one subnet's alpha in raw units, of which 10^9 make one alpha. The chain keeps
/// alpha as a `u64` of raw units.
///
/// At netuid 0 the chain's alpha is TAO, one raw unit per rao. `Alpha::root_tao` names that
/// conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Alpha(u64);

impl Alpha {
    /// Zero alpha.
    pub const ZERO: Alpha = Alpha(0);

    /// Wraps an amount of raw alpha.
    pub const fn new(n: u64) -> Self {
        Self(n)
    }

    /// Returns the amount.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The sum of both amounts. Panics when it does not fit, which no two amounts of one subnet
    /// reach, because a subnet issues at most 21 × 10^15 raw alpha.
    pub const fn strict_add(self, other: Alpha) -> Alpha {
        Alpha(self.0.strict_add(other.0))
    }

    /// The same amount as TAO, which is what alpha at netuid 0 is.
    pub const fn root_tao(self) -> Rao {
        Rao(self.0)
    }
}

impl fmt::Display for Alpha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A validator's take, the share of its nominators' dividends it keeps, out of 65,535 as the
/// chain's `Delegates` stores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Take(u16);

impl Take {
    /// No take.
    pub const ZERO: Take = Take(0);

    /// Wraps a raw take, out of 65,535.
    pub const fn new(raw: u16) -> Self {
        Self(raw)
    }

    /// Returns the raw take, out of 65,535.
    pub const fn get(self) -> u16 {
        self.0
    }

    /// The take as a fraction of 1, so 65,535 is 1.
    pub fn fraction(self) -> f64 {
        f64::from(self.0) / f64::from(u16::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_take_is_its_raw_value_over_65535() {
        assert_eq!(Take::new(0).fraction(), 0.0);
        assert_eq!(Take::new(65_535).fraction(), 1.0);
        assert_eq!(Take::new(11_796).fraction(), 11_796.0 / 65_535.0);
        assert!((Take::new(11_796).fraction() - 0.18).abs() < 1e-4);
    }

    #[test]
    fn root_alpha_is_the_same_number_of_rao() {
        assert_eq!(Alpha::new(0).root_tao(), Rao::new(0));
        assert_eq!(
            Alpha::new(1_500_000_000).root_tao(),
            Rao::new(1_500_000_000)
        );
        assert_eq!(Alpha::new(u64::MAX).root_tao(), Rao::new(u64::MAX));
    }

    #[test]
    fn a_wide_sum_holds_every_rao_and_refuses_to_wrap() {
        let max = RaoSum::from(Rao::new(u64::MAX));

        assert_eq!(max, RaoSum::new(18_446_744_073_709_551_615));
        assert_eq!(
            max.checked_add(max),
            Some(RaoSum::new(36_893_488_147_419_103_230))
        );
        assert_eq!(RaoSum::new(u128::MAX).checked_add(RaoSum::new(1)), None);
        assert_eq!(
            RaoSum::new(7).checked_sub(RaoSum::new(3)),
            Some(RaoSum::new(4))
        );
        assert_eq!(RaoSum::new(3).checked_sub(RaoSum::new(7)), None);
    }

    #[test]
    fn alpha_adds_within_a_subnet() {
        assert_eq!(
            Alpha::new(10_683_760_683_760_683).strict_add(Alpha::new(3_100_000_000_000_000)),
            Alpha::new(13_783_760_683_760_683)
        );
    }

    #[test]
    fn amounts_print_as_their_integer() {
        assert_eq!(Rao::new(42).to_string(), "42");
        assert_eq!(Alpha::new(42).to_string(), "42");
        assert_eq!(RaoSum::new(u128::MAX).to_string(), u128::MAX.to_string());
    }
}
