//! Account keys. Events and storage name a hotkey and a coldkey side by side, so each has its own type.

use scale_decode::DecodeAsType;
use std::fmt;

use crate::block::write_hex;

/// A hotkey: the account a neuron or validator runs as. It prints as `0x` and 64 hex digits.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DecodeAsType)]
pub struct Hotkey([u8; 32]);

impl Hotkey {
    /// The account with the public key `bytes`.
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Returns the account's 32 bytes.
    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

/// A coldkey: the account that owns stake and hotkeys. It prints as `0x` and 64 hex digits.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DecodeAsType)]
pub struct Coldkey([u8; 32]);

impl Coldkey {
    /// The account with the public key `bytes`.
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Returns the account's 32 bytes.
    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for Coldkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}
