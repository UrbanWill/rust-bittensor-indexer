//! Amounts of TAO.

use std::fmt;

/// An amount in rao, one billionth of a TAO.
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
