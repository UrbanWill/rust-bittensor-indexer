//! The `validators` job's read: every chain value the validator snapshot is computed from.

use bt_domain::{BlockRef, Coldkey, Hotkey, NetUid, ValidatorInputs, chain_text};
use scale_decode::DecodeAsType;
use std::collections::BTreeSet;
use subxt::Metadata;
use subxt::ext::frame_decode::storage::{
    IntoDecodableValues, decode_storage_key, decode_storage_key_values, encode_storage_key,
};
use subxt::ext::scale_decode::IntoVisitor;

use crate::decode::decode_declared;
use crate::paging::{read_all_pages, read_keys};
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes};

const PALLET: &str = "SubtensorModule";
const DELEGATES: &str = "Delegates";
const ALPHA: &str = "TotalHotkeyAlpha";
const STAKING: &str = "StakingHotkeys";
const DIVIDENDS: &str = "AlphaDividendsPerSubnet";
const OWNER: &str = "Owner";
const IDENTITIES: &str = "IdentitiesV2";
const MOVING_PRICE: &str = "SubnetMovingPrice";
const TAO_WEIGHT: &str = "TaoWeight";

/// `ChainIdentityOfV2`. Its other six fields are skipped by name.
#[derive(DecodeAsType)]
struct ChainIdentity {
    name: Vec<u8>,
}

impl<S: BlockSource> Chain<S> {
    /// Reads every `Delegates` entry at `at`: each delegate with its take, sorted by hotkey.
    ///
    /// The take decodes as `u16` in every era. Specs through 424 store a `u16`, and from 432 a
    /// `PerU16`, which wraps the same two bytes.
    pub async fn delegates(&self, at: BlockRef) -> Result<Vec<(Hotkey, u16)>, ChainError> {
        let (_, md) = self.metadata(at, Decodes::Storage).await?;
        let mut delegates: Vec<_> = self
            .read_map::<(Hotkey,), u16>(at, &md, DELEGATES)
            .await?
            .into_iter()
            .map(|((hotkey,), take)| (hotkey, take))
            .collect();
        delegates.sort_unstable();
        Ok(delegates)
    }

    /// Reads every input of the validator snapshot at `at`, with the executing spec's metadata.
    ///
    /// `Delegates`, `TotalHotkeyAlpha`, `StakingHotkeys`, `AlphaDividendsPerSubnet`, and
    /// `NetworksAdded` are read whole, page by page. `Owner` is read by key for each delegate,
    /// `IdentitiesV2` for each distinct owner, and `SubnetMovingPrice` for each subnet in
    /// `NetworksAdded`. Each keyed read goes out in requests of one page of keys. An item the
    /// executing spec does not declare fails the read, because the snapshot needs every one (D6).
    /// Every item is declared from spec 233.
    pub async fn validator_inputs(&self, at: BlockRef) -> Result<ValidatorInputs, ChainError> {
        let (_, md) = self.metadata(at, Decodes::Storage).await?;

        let delegates = self.delegates(at).await?;
        let owners = self.owners(at, &md, &delegates).await?;
        let names = self.names(at, &md, &owners).await?;

        let mut alpha: Vec<_> = self
            .read_map::<(Hotkey, u16), u64>(at, &md, ALPHA)
            .await?
            .into_iter()
            .map(|((hotkey, netuid), alpha)| (hotkey, NetUid::new(netuid), alpha))
            .collect();
        alpha.sort_unstable();

        let mut staking: Vec<_> = self
            .read_map::<(Coldkey,), Vec<Hotkey>>(at, &md, STAKING)
            .await?
            .into_iter()
            .map(|((coldkey,), hotkeys)| (coldkey, hotkeys))
            .collect();
        staking.sort_unstable_by_key(|&(coldkey, _)| coldkey);

        let mut dividends: Vec<_> = self
            .read_map::<(u16, Hotkey), u64>(at, &md, DIVIDENDS)
            .await?
            .into_iter()
            .map(|((netuid, hotkey), dividend)| (NetUid::new(netuid), hotkey, dividend))
            .collect();
        dividends.sort_unstable();

        let (moving_price_bits, tao_weight) = self.moving_prices(at, &md).await?;

        Ok(ValidatorInputs {
            delegates,
            alpha,
            staking,
            owners,
            names,
            moving_price_bits,
            tao_weight,
            dividends,
        })
    }

    /// Reads every entry of the map `entry`, page by page, in the node's key order.
    async fn read_map<K: IntoDecodableValues, V: IntoVisitor>(
        &self,
        at: BlockRef,
        md: &Metadata,
        entry: &'static str,
    ) -> Result<Vec<(K, V)>, ChainError> {
        let prefix = encode_storage_key(PALLET, entry, (), md, md.types())
            .map_err(|e| DecodeError::state(at, Decodes::Storage, entry, e))?;
        let entries = read_all_pages(self, at, prefix, self.page).await?;
        let map = entries
            .into_iter()
            .map(|(key, value)| {
                let parts = decode_storage_key(PALLET, entry, &mut &*key, md, md.types())
                    .map_err(|e| DecodeError::state(at, Decodes::Storage, entry, e))?;
                let key = decode_storage_key_values::<K, _>(&key, &parts, md.types())
                    .map_err(|e| DecodeError::state(at, Decodes::Storage, entry, e))?;
                let value = decode_declared(md, at, PALLET, entry, Some(&value))?;
                Ok((key, value))
            })
            .collect::<Result<_, DecodeError>>()?;
        Ok(map)
    }

    /// Reads the `Owner` of each delegate, in the order of `delegates`.
    async fn owners(
        &self,
        at: BlockRef,
        md: &Metadata,
        delegates: &[(Hotkey, u16)],
    ) -> Result<Vec<(Hotkey, Coldkey)>, ChainError> {
        let keys = delegates
            .iter()
            .map(|(hotkey, _)| {
                encode_storage_key(PALLET, OWNER, (*hotkey.bytes(),), md, md.types())
                    .map_err(|e| DecodeError::state(at, Decodes::Storage, OWNER, e))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let page = read_keys(self, at, keys, self.page).await?;

        let mut values = page.values();
        let owners = delegates
            .iter()
            .map(|&(hotkey, _)| {
                let owner = decode_declared(md, at, PALLET, OWNER, values.next(at, OWNER)?)?;
                Ok((hotkey, owner))
            })
            .collect::<Result<_, DecodeError>>()?;
        Ok(owners)
    }

    /// Reads the `IdentitiesV2` name of each distinct owner, sorted by coldkey.
    async fn names(
        &self,
        at: BlockRef,
        md: &Metadata,
        owners: &[(Hotkey, Coldkey)],
    ) -> Result<Vec<(Coldkey, Option<String>)>, ChainError> {
        let coldkeys: BTreeSet<Coldkey> = owners.iter().map(|&(_, coldkey)| coldkey).collect();
        let keys = coldkeys
            .iter()
            .map(|coldkey| {
                encode_storage_key(PALLET, IDENTITIES, (*coldkey.bytes(),), md, md.types())
                    .map_err(|e| DecodeError::state(at, Decodes::Storage, IDENTITIES, e))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let page = read_keys(self, at, keys, self.page).await?;

        let mut values = page.values();
        let names = coldkeys
            .into_iter()
            .map(|coldkey| {
                let name = match values.next(at, IDENTITIES)? {
                    Some(bytes) => {
                        let identity: ChainIdentity =
                            decode_declared(md, at, PALLET, IDENTITIES, Some(bytes))?;
                        chain_text(&identity.name)
                    }
                    None => None,
                };
                Ok((coldkey, name))
            })
            .collect::<Result<_, DecodeError>>()?;
        Ok(names)
    }

    /// Reads `SubnetMovingPrice` for each subnet in `NetworksAdded`, and `TaoWeight`.
    async fn moving_prices(
        &self,
        at: BlockRef,
        md: &Metadata,
    ) -> Result<(Vec<(NetUid, i128)>, u64), ChainError> {
        let netuids = self.netuids(at, md).await?;
        let mut keys = vec![
            encode_storage_key(PALLET, TAO_WEIGHT, (), md, md.types())
                .map_err(|e| DecodeError::state(at, Decodes::Storage, TAO_WEIGHT, e))?,
        ];
        for netuid in &netuids {
            keys.push(
                encode_storage_key(PALLET, MOVING_PRICE, (netuid.get(),), md, md.types())
                    .map_err(|e| DecodeError::state(at, Decodes::Storage, MOVING_PRICE, e))?,
            );
        }
        let page = read_keys(self, at, keys, self.page).await?;

        let mut values = page.values();
        let tao_weight = decode_declared(md, at, PALLET, TAO_WEIGHT, values.next(at, TAO_WEIGHT)?)?;
        let bits = netuids
            .into_iter()
            .map(|netuid| {
                let bytes = values.next(at, MOVING_PRICE)?;
                Ok((
                    netuid,
                    decode_declared(md, at, PALLET, MOVING_PRICE, bytes)?,
                ))
            })
            .collect::<Result<_, DecodeError>>()?;
        Ok((bits, tao_weight))
    }
}
