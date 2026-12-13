//! Epoch detection and the rows an epoch yields.

use crate::{Alpha, BlockNumber, Hotkey, NetUid};

/// One hotkey's dividend at a subnet's epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpochDividend {
    /// The subnet that ran the epoch.
    pub netuid: NetUid,
    /// The hotkey that earned the dividend.
    pub hotkey: Hotkey,
    /// The dividend, nonzero.
    pub dividend: Alpha,
    /// The hotkey's alpha at the epoch. `None` when the executing spec does not declare the item.
    pub stake_at_epoch: Option<Alpha>,
}

/// Returns the subnets that ran an epoch at block `at`, sorted by netuid.
///
/// `last_step` is each subnet's `LastMechansimStepBlock`. A subnet stepped at `at` when its value
/// equals `at`. Root has no epoch of this kind, so it is skipped.
pub fn epoch_netuids(at: BlockNumber, last_step: &[(NetUid, u64)]) -> Vec<NetUid> {
    let at = u64::from(at);
    let mut netuids: Vec<NetUid> = last_step
        .iter()
        .filter(|&&(netuid, step)| netuid != NetUid::ROOT && step == at)
        .map(|&(netuid, _)| netuid)
        .collect();
    netuids.sort();
    netuids
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(netuid: u16, block: u64) -> (NetUid, u64) {
        (NetUid::new(netuid), block)
    }

    #[test]
    fn epoch_netuids_keeps_equal_block_and_skips_root() {
        let last_step = [step(0, 100), step(1, 100), step(2, 99), step(3, 101)];
        assert_eq!(
            epoch_netuids(BlockNumber::new(100), &last_step),
            [NetUid::new(1)]
        );
    }

    #[test]
    fn epoch_netuids_sorts_by_netuid() {
        let last_step = [step(9, 7), step(2, 7), step(5, 7)];
        assert_eq!(
            epoch_netuids(BlockNumber::new(7), &last_step),
            [NetUid::new(2), NetUid::new(5), NetUid::new(9)]
        );
    }

    #[test]
    fn epoch_netuids_is_empty_when_no_subnet_stepped() {
        assert!(epoch_netuids(BlockNumber::new(7), &[step(1, 6), step(2, 8)]).is_empty());
        assert!(epoch_netuids(BlockNumber::new(7), &[]).is_empty());
    }
}
