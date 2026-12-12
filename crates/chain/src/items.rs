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
    Item::Storage(SUBTENSOR, "NetworkRegisteredAt"),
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
    use crate::decode::{decode_value, storage_key};
    use bt_domain::{BlockHash, BlockNumber, BlockRef, SpecAt, SpecVersion};
    use serde_json::Value;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use subxt::ext::codec::Decode;
    use subxt::ext::frame_decode::storage::encode_storage_key;

    fn fixture_files(dir: &str, extension: &str) -> Vec<PathBuf> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures")
            .join(dir);
        let files = fs::read_dir(dir).unwrap();
        files
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == extension))
            .collect()
    }

    fn committed_metadata() -> Vec<Metadata> {
        fixture_files("metadata", "scale")
            .into_iter()
            .map(|path| Metadata::decode(&mut fs::read(path).unwrap().as_slice()).unwrap())
            .collect()
    }

    /// The `epochs` job decodes the item as a `u64` under a `u16` netuid at every spec, with no
    /// era struct.
    #[test]
    fn every_committed_metadata_declares_network_registered_at_as_a_u64_by_netuid() {
        let at = BlockRef {
            number: BlockNumber::new(0),
            hash: BlockHash([0; 32]),
            spec: SpecAt {
                executed_by: SpecVersion::new(0),
                state: SpecVersion::new(0),
            },
        };
        let mds = committed_metadata();
        assert_eq!(mds.len(), 17);

        for md in &mds {
            let key = storage_key(md, at, "NetworkRegisteredAt", (7_u16,)).unwrap();
            let unset: Option<u64> =
                decode_value(md, at, SUBTENSOR, "NetworkRegisteredAt", None).unwrap();
            let set: Option<u64> = decode_value(
                md,
                at,
                SUBTENSOR,
                "NetworkRegisteredAt",
                Some(&9_260_479_u64.to_le_bytes()),
            )
            .unwrap();

            // Two 16-byte hashes of the pallet and the item, then the netuid with no hash.
            assert_eq!(key.len(), 34);
            assert_eq!(key.get(32..), Some([7, 0].as_slice()));
            assert_eq!((unset, set), (Some(0), Some(9_260_479)));
        }
    }

    #[test]
    fn every_listed_item_is_declared_by_a_committed_metadata() {
        let mds = committed_metadata();
        let undeclared: Vec<Item> = READS
            .iter()
            .chain(EVENTS)
            .copied()
            .filter(|&item| !mds.iter().any(|md| declares(md, item)))
            .collect();
        assert_eq!(undeclared, [], "no committed metadata declares these");
    }

    /// A fixture records what a job's own read asked for, so a job that reads an item `READS`
    /// lacks fails here as soon as its fixture is recorded.
    #[test]
    fn every_recorded_read_is_a_listed_item() {
        let mds = committed_metadata();
        let mut entries = BTreeSet::new();
        let mut calls = BTreeSet::new();
        for &item in READS {
            match item {
                Item::Storage(pallet, entry) => {
                    let md = mds.iter().find(|md| declares(md, item)).unwrap();
                    let prefix = encode_storage_key(pallet, entry, (), md, md.types()).unwrap();
                    entries.insert(format!("0x{}", hex::encode(prefix)));
                }
                Item::Api(api, method) => drop(calls.insert(format!("{api}_{method}"))),
                Item::Event(..) => {}
            }
        }

        for path in fixture_files("state", "json") {
            let fixture: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let list = |field: &str| fixture[field].as_array().unwrap().iter();
            let pages = list("prefixes").flat_map(|p| p["pages"].as_array().unwrap().iter());
            let keys = list("storage")
                .chain(pages.flat_map(|page| page.as_array().unwrap().iter()))
                .map(|entry| &entry["key"])
                .chain(list("prefixes").map(|p| &p["prefix"]));
            for key in keys {
                let key = key.as_str().unwrap();
                let entry = key.get(..66).unwrap_or(key);
                assert!(entries.contains(entry), "{}: {key}", path.display());
            }
            for call in list("calls") {
                let name = call["name"].as_str().unwrap();
                assert!(calls.contains(name), "{}: {name}", path.display());
            }
        }
    }
}
