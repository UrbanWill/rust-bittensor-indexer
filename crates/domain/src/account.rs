//! Account keys. Events and storage name a hotkey and a coldkey side by side, so each has its own type.

use scale_decode::DecodeAsType;
use std::fmt;
use subxt_utils_accountid32::AccountId32;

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

    /// Parses an SS58 address with prefix 42, the text `Serialize` writes. Any other string is
    /// `None`, and so is the address of another network.
    pub fn from_ss58(s: &str) -> Option<Hotkey> {
        let account: AccountId32 = s.parse().ok()?;
        // The parser takes every prefix from 0 to 16,383. Only prefix 42 encodes back to `s`.
        (account.to_string() == s).then_some(Hotkey(account.0))
    }

    /// Returns the SS58 address with prefix 42, the text `Serialize` writes.
    pub fn to_ss58(&self) -> String {
        AccountId32(self.0).to_string()
    }
}

impl fmt::Debug for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

impl serde::Serialize for Hotkey {
    /// Writes the SS58 address with prefix 42, such as
    /// `"5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"`.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&AccountId32(self.0))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The `//Alice` development account.
    const ALICE: [u8; 32] = [
        0xd4, 0x35, 0x93, 0xc7, 0x15, 0xfd, 0xd3, 0x1c, 0x61, 0x14, 0x1a, 0xbd, 0x04, 0xa9, 0x9f,
        0xd6, 0x82, 0x2c, 0x85, 0x58, 0x85, 0x4c, 0xcd, 0xe3, 0x9a, 0x56, 0x84, 0xe7, 0xa5, 0x6d,
        0xa2, 0x7d,
    ];
    const ALICE_PREFIX_42: &str = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY";

    #[test]
    fn from_ss58_parses_a_prefix_42_address() {
        assert_eq!(Hotkey::from_ss58(ALICE_PREFIX_42), Some(Hotkey::new(ALICE)));
    }

    #[test]
    fn to_ss58_writes_the_prefix_42_address() {
        assert_eq!(Hotkey::new(ALICE).to_ss58(), ALICE_PREFIX_42);
    }

    #[test]
    fn from_ss58_refuses_the_same_account_under_another_prefix() {
        let polkadot = "15oF4uVJwmo4TdGW7VfQxNLavjCXviqxT9S1MgbjMNHr6Sp5";
        let kusama = "HNZata7iMYWmk5RvZRTiAsSDhV8366zq2YGb3tLH5Upf74F";

        assert_eq!(Hotkey::from_ss58(polkadot), None);
        assert_eq!(Hotkey::from_ss58(kusama), None);
    }

    #[test]
    fn from_ss58_refuses_a_string_that_is_not_an_address() {
        let bad_checksum = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQZ";
        let hex = "0xd43593c715fdd31c61141abd04a99fd6822c8558854ccde39a5684e7a56da27d";

        for text in [bad_checksum, hex, "hotkey-earner", "", "5", " "] {
            assert_eq!(Hotkey::from_ss58(text), None, "{text:?}");
        }
    }
}
