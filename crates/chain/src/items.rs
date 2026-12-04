//! The items we read or decode, and whether a metadata declares each of them.

use std::fmt;
use subxt::Metadata;

/// A storage entry, runtime API method, or event that a metadata may declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Item {
    /// A storage entry, as pallet name and entry name.
    Storage(&'static str, &'static str),
    /// A runtime API method, as trait name and method name.
    Api(&'static str, &'static str),
    /// An event, as pallet name and variant name.
    Event(&'static str, &'static str),
}

impl fmt::Display for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Item::Storage(pallet, entry) => write!(f, "storage {pallet}.{entry}"),
            Item::Api(api, method) => write!(f, "api {api}.{method}"),
            Item::Event(pallet, event) => write!(f, "event {pallet}.{event}"),
        }
    }
}

pub(crate) const SUBTENSOR: &str = "SubtensorModule";

/// Every storage entry and runtime API method that release 1's jobs read.
pub const READS: &[Item] = &[
    Item::Storage("Timestamp", "Now"),
    Item::Storage("System", "Events"),
    Item::Storage(SUBTENSOR, "NetworksAdded"),
    Item::Storage(SUBTENSOR, "SubnetTAO"),
    Item::Storage(SUBTENSOR, "SubnetAlphaIn"),
    Item::Storage(SUBTENSOR, "SubnetAlphaOut"),
    Item::Storage(SUBTENSOR, "SubnetVolume"),
    Item::Storage(SUBTENSOR, "SubnetTaoProvided"),
    Item::Storage(SUBTENSOR, "SubnetAlphaInProvided"),
    Item::Api("SwapRuntimeApi", "current_alpha_price"),
    Item::Api("SwapRuntimeApi", "current_alpha_price_all"),
    Item::Storage(SUBTENSOR, "LastMechansimStepBlock"),
    Item::Storage(SUBTENSOR, "AlphaDividendsPerSubnet"),
    Item::Storage(SUBTENSOR, "TotalHotkeyAlphaLastEpoch"),
    Item::Api("BetaBasketRuntimeApi", "get_all_validator_baskets"),
    Item::Storage(SUBTENSOR, "BasketRate"),
    Item::Storage(SUBTENSOR, "SubnetIdentitiesV3"),
    Item::Storage(SUBTENSOR, "Delegates"),
    Item::Storage(SUBTENSOR, "TotalHotkeyAlpha"),
    Item::Storage(SUBTENSOR, "StakingHotkeys"),
    Item::Storage(SUBTENSOR, "Owner"),
    Item::Storage(SUBTENSOR, "IdentitiesV2"),
    Item::Storage(SUBTENSOR, "SubnetMovingPrice"),
    Item::Storage(SUBTENSOR, "TaoWeight"),
];

/// Every event that release 2's `events` job decodes.
pub const EVENTS: &[Item] = &[
    Item::Event(SUBTENSOR, "StakeAdded"),
    Item::Event(SUBTENSOR, "StakeRemoved"),
    Item::Event(SUBTENSOR, "StakeMoved"),
    Item::Event(SUBTENSOR, "StakeTransferred"),
    Item::Event(SUBTENSOR, "StakeSwapped"),
    Item::Event(SUBTENSOR, "AlphaRecycled"),
    Item::Event(SUBTENSOR, "AlphaBurned"),
    Item::Event(SUBTENSOR, "HotkeySwapped"),
    Item::Event(SUBTENSOR, "HotkeySwappedOnSubnet"),
    Item::Event(SUBTENSOR, "ColdkeySwapped"),
    Item::Event(SUBTENSOR, "RootClaimed"),
    Item::Event(SUBTENSOR, "NetworkAdded"),
    Item::Event(SUBTENSOR, "NetworkRemoved"),
    Item::Event(SUBTENSOR, "NetworkDissolveCleanupCompleted"),
    Item::Event(SUBTENSOR, "BasketDeposited"),
    Item::Event(SUBTENSOR, "BasketStakedIn"),
    Item::Event(SUBTENSOR, "BasketClaimed"),
    Item::Event(SUBTENSOR, "BasketHoldingConverted"),
    Item::Event("Balances", "Transfer"),
    Item::Event("Swap", "LiquidityAdded"),
    Item::Event("Swap", "LiquidityRemoved"),
    Item::Event("Swap", "LiquidityModified"),
];

/// Reports whether `md` declares `item`.
pub fn declares(md: &Metadata, item: Item) -> bool {
    match item {
        Item::Storage(pallet, entry) => md
            .pallet_by_name(pallet)
            .and_then(|p| p.storage())
            .and_then(|s| s.entry_by_name(entry))
            .is_some(),
        Item::Api(api, method) => md
            .runtime_api_trait_by_name(api)
            .and_then(|t| t.method_by_name(method))
            .is_some(),
        Item::Event(pallet, event) => md
            .pallet_by_name(pallet)
            .and_then(|p| p.event_variants())
            .is_some_and(|variants| variants.iter().any(|v| v.name == event)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use subxt::ext::codec::Decode;

    #[test]
    fn every_listed_item_is_declared_by_a_committed_metadata() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/metadata");
        let mds: Vec<Metadata> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let bytes = fs::read(entry.unwrap().path()).unwrap();
                Metadata::decode(&mut bytes.as_slice()).unwrap()
            })
            .collect();

        let undeclared: Vec<Item> = READS
            .iter()
            .chain(EVENTS)
            .copied()
            .filter(|&item| !mds.iter().any(|md| declares(md, item)))
            .collect();
        assert_eq!(undeclared, [], "no committed metadata declares these");
    }
}
