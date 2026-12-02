//! Subnet ids.

use std::fmt;

/// A subnet id. The chain counts subnets in `u16`.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct NetUid(u16);

impl NetUid {
    /// The root subnet. It has no pool, so it has no price.
    pub const ROOT: Self = Self(0);

    /// Wraps a subnet id.
    pub const fn new(n: u16) -> Self {
        Self(n)
    }

    /// Returns the id.
    pub const fn get(self) -> u16 {
        self.0
    }
}

impl fmt::Display for NetUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
