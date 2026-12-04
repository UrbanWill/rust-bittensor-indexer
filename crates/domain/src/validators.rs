//! What the `validators` job reads from the chain at one block.

use crate::{Coldkey, Hotkey, NetUid};

/// Every chain value the validator snapshot is computed from, at one block. Each list is sorted
/// by its key, so the same block always gives the same value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatorInputs {
    /// Each delegate with its take, from `Delegates`. The take is out of 65,535.
    pub delegates: Vec<(Hotkey, u16)>,
    /// Each hotkey's total alpha on each subnet, from `TotalHotkeyAlpha`.
    pub alpha: Vec<(Hotkey, NetUid, u64)>,
    /// Each coldkey with the hotkeys it stakes to, from `StakingHotkeys`. Each hotkey list keeps
    /// the chain's order.
    pub staking: Vec<(Coldkey, Vec<Hotkey>)>,
    /// The owner of each delegate, from `Owner`.
    pub owners: Vec<(Hotkey, Coldkey)>,
    /// The identity name of each owner in `owners`, from `IdentitiesV2`. `None` when the owner has
    /// no identity or its name is empty.
    pub names: Vec<(Coldkey, Option<String>)>,
    /// The raw bits of each subnet's `I96F32` `SubnetMovingPrice`, for every subnet but root.
    pub moving_price_bits: Vec<(NetUid, i128)>,
    /// `TaoWeight`, out of `u64::MAX`.
    pub tao_weight: u64,
    /// Every `AlphaDividendsPerSubnet` entry, zeros included.
    pub dividends: Vec<(NetUid, Hotkey, u64)>,
}
