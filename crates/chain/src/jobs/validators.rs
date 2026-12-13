//! The `validators` job's read: every chain value the validator snapshot is computed from.

use bt_domain::{Alpha, BlockRef, Coldkey, Hotkey, NetUid, Take, ValidatorInputs, chain_text};
use scale_decode::DecodeAsType;
use std::collections::BTreeSet;
use subxt::Metadata;

use crate::decode::{decode_declared, storage_key};
use crate::items::SUBTENSOR;
use crate::paging::{decode_map, read_all_pages, read_keys, read_map};
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes};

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

/// Decodes `TotalHotkeyAlpha` entries, each a full storage key with its SCALE value as a paged
/// read returns them, into `(hotkey, netuid, alpha)` in the order given. Public for the benchmark
/// that times one recorded page.
#[doc(hidden)]
pub fn decode_total_hotkey_alpha(
    md: &Metadata,
    at: BlockRef,
    entries: &[(Vec<u8>, Vec<u8>)],
) -> Result<Vec<(Hotkey, NetUid, Alpha)>, DecodeError> {
    let alpha = decode_map::<(Hotkey, u16), u64>(md, at, ALPHA, entries)?
        .into_iter()
        .map(|((hotkey, netuid), alpha)| (hotkey, NetUid::new(netuid), Alpha::new(alpha)))
        .collect();
    Ok(alpha)
}

impl<S: BlockSource> Chain<S> {
    /// Reads every `Delegates` entry at `at`: each delegate with its take, sorted by hotkey.
    ///
    /// The take decodes as `u16` in every era. Specs through 424 store a `u16`, and from 432 a
    /// `PerU16`, which wraps the same two bytes.
    pub async fn delegates(&self, at: BlockRef) -> Result<Vec<(Hotkey, Take)>, ChainError> {
        let (_, md) = self.metadata(at, Decodes::Storage).await?;
        let mut delegates: Vec<_> = read_map::<_, _, (Hotkey,), u16>(self, at, &md, DELEGATES, ())
            .await?
            .into_iter()
            .map(|((hotkey,), take)| (hotkey, Take::new(take)))
            .collect();
        delegates.sort_unstable();
        Ok(delegates)
    }

    /// Reads every input of the validator snapshot at `at`, with the executing spec's metadata.
    ///
    /// `Delegates`, `TotalHotkeyAlpha`, `StakingHotkeys`, `AlphaDividendsPerSubnet`, and
    /// `NetworksAdded` are read whole, page by page. `Owner` is read by key for each delegate,
    /// `IdentitiesV2` for each distinct owner, and `SubnetMovingPrice` for each subnet in
    /// `NetworksAdded`. Each keyed read goes out in requests of one page of keys. The reads that
    /// do not wait for another one run at once, all at `at`. An item the
    /// executing spec does not declare fails the read, because the snapshot needs every one (D6).
    /// Every item is declared from spec 233.
    pub async fn validator_inputs(&self, at: BlockRef) -> Result<ValidatorInputs, ChainError> {
        let (_, md) = self.metadata(at, Decodes::Storage).await?;

        let delegates_and_names = async {
            let delegates = self.delegates(at).await?;
            let owners = self.owners(at, &md, &delegates).await?;
            let names = self.names(at, &md, &owners).await?;
            Ok::<_, ChainError>((delegates, owners, names))
        };
        let alpha = async {
            let entries =
                read_all_pages(self, at, storage_key(&md, at, ALPHA, ())?, self.page).await?;
            let mut alpha = decode_total_hotkey_alpha(&md, at, &entries)?;
            alpha.sort_unstable();
            Ok(alpha)
        };
        let staking = async {
            let mut staking: Vec<_> =
                read_map::<_, _, (Coldkey,), Vec<Hotkey>>(self, at, &md, STAKING, ())
                    .await?
                    .into_iter()
                    .map(|((coldkey,), hotkeys)| (coldkey, hotkeys))
                    .collect();
            staking.sort_unstable_by_key(|&(coldkey, _)| coldkey);
            Ok(staking)
        };
        let dividends = async {
            let mut dividends: Vec<_> =
                read_map::<_, _, (u16, Hotkey), u64>(self, at, &md, DIVIDENDS, ())
                    .await?
                    .into_iter()
                    .map(|((netuid, hotkey), dividend)| {
                        (NetUid::new(netuid), hotkey, Alpha::new(dividend))
                    })
                    .collect();
            dividends.sort_unstable();
            Ok(dividends)
        };
        let (
            (delegates, owners, names),
            alpha,
            staking,
            dividends,
            (moving_price_bits, tao_weight),
        ) = tokio::try_join!(
            delegates_and_names,
            alpha,
            staking,
            dividends,
            self.moving_prices(at, &md)
        )?;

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

    async fn owners(
        &self,
        at: BlockRef,
        md: &Metadata,
        delegates: &[(Hotkey, Take)],
    ) -> Result<Vec<(Hotkey, Coldkey)>, ChainError> {
        let keys = delegates
            .iter()
            .map(|(hotkey, _)| storage_key(md, at, OWNER, (*hotkey.bytes(),)))
            .collect::<Result<Vec<_>, _>>()?;
        let page = read_keys(self, at, keys.clone(), self.page).await?;

        let values = page.by_key();
        let owners = delegates
            .iter()
            .zip(&keys)
            .map(|(&(hotkey, _), key)| {
                let owner = decode_declared(md, at, SUBTENSOR, OWNER, values.get(at, OWNER, key)?)?;
                Ok((hotkey, owner))
            })
            .collect::<Result<_, DecodeError>>()?;
        Ok(owners)
    }

    async fn names(
        &self,
        at: BlockRef,
        md: &Metadata,
        owners: &[(Hotkey, Coldkey)],
    ) -> Result<Vec<(Coldkey, Option<String>)>, ChainError> {
        let coldkeys: BTreeSet<Coldkey> = owners.iter().map(|&(_, coldkey)| coldkey).collect();
        let keys = coldkeys
            .iter()
            .map(|coldkey| storage_key(md, at, IDENTITIES, (*coldkey.bytes(),)))
            .collect::<Result<Vec<_>, _>>()?;
        let page = read_keys(self, at, keys.clone(), self.page).await?;

        let values = page.by_key();
        let names = coldkeys
            .into_iter()
            .zip(&keys)
            .map(|(coldkey, key)| {
                let name = match values.get(at, IDENTITIES, key)? {
                    Some(bytes) => {
                        let identity: ChainIdentity =
                            decode_declared(md, at, SUBTENSOR, IDENTITIES, Some(bytes))?;
                        chain_text(&identity.name)
                    }
                    None => None,
                };
                Ok((coldkey, name))
            })
            .collect::<Result<_, DecodeError>>()?;
        Ok(names)
    }

    async fn moving_prices(
        &self,
        at: BlockRef,
        md: &Metadata,
    ) -> Result<(Vec<(NetUid, i128)>, u64), ChainError> {
        let netuids = self.netuids(at, md).await?;
        let weight_key = storage_key(md, at, TAO_WEIGHT, ())?;
        let price_keys = netuids
            .iter()
            .map(|netuid| storage_key(md, at, MOVING_PRICE, (netuid.get(),)))
            .collect::<Result<Vec<_>, _>>()?;
        let keys = std::iter::once(weight_key.clone())
            .chain(price_keys.iter().cloned())
            .collect();
        let page = read_keys(self, at, keys, self.page).await?;

        let values = page.by_key();
        let tao_weight = decode_declared(
            md,
            at,
            SUBTENSOR,
            TAO_WEIGHT,
            values.get(at, TAO_WEIGHT, &weight_key)?,
        )?;
        let bits = netuids
            .into_iter()
            .zip(&price_keys)
            .map(|(netuid, key)| {
                let bytes = values.get(at, MOVING_PRICE, key)?;
                Ok((
                    netuid,
                    decode_declared(md, at, SUBTENSOR, MOVING_PRICE, bytes)?,
                ))
            })
            .collect::<Result<_, DecodeError>>()?;
        Ok((bits, tao_weight))
    }
}
