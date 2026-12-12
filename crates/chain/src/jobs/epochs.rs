//! The `epochs` job: the dividends of every subnet that ran an epoch at one block.

use bt_domain::{
    BlockNumber, BlockRef, BlockState, EpochDividend, Epochs, Hotkey, NetUid, SubnetRegistration,
    epoch_netuids,
};
use subxt::Metadata;

use crate::decode::{decode_declared, decode_timestamp, storage_key, timestamp_key};
use crate::items::SUBTENSOR;
use crate::paging::read_map;
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes, Item, StorageQuery, declares};

/// The chain spells it `Mechansim`.
const LAST_STEP: &str = "LastMechansimStepBlock";
const DIVIDENDS: &str = "AlphaDividendsPerSubnet";
const STAKE_AT_EPOCH: &str = "TotalHotkeyAlphaLastEpoch";
const REGISTERED_AT: &str = "NetworkRegisteredAt";

impl<S: BlockSource> Chain<S> {
    /// Reads the subnets that ran an epoch at `at`, and their nonzero dividends.
    ///
    /// A subnet ran an epoch when its `LastMechansimStepBlock` equals the block number. An
    /// executing spec that does not declare `LastMechansimStepBlock` or `AlphaDividendsPerSubnet`
    /// gives no epoch and no dividends, never an error. One that does not declare
    /// `TotalHotkeyAlphaLastEpoch` gives `None` for `stake_at_epoch`, never 0 (D6).
    ///
    /// The same request reads `NetworkRegisteredAt` of every subnet. An executing spec that does
    /// not declare it gives no registrations, never a registration at block 0.
    pub async fn epochs(&self, at: BlockRef) -> Result<Epochs, ChainError> {
        let (_, md) = self.metadata(at, Decodes::Storage).await?;
        let declared = [LAST_STEP, DIVIDENDS]
            .iter()
            .all(|&entry| declares(&md, Item::Storage(SUBTENSOR, entry)));
        let netuids = if declared {
            self.netuids(at, &md).await?
        } else {
            Vec::new()
        };

        let registered: &[NetUid] = if declares(&md, Item::Storage(SUBTENSOR, REGISTERED_AT)) {
            &netuids
        } else {
            &[]
        };

        let mut keys = vec![timestamp_key(&md, at)?];
        for netuid in &netuids {
            keys.push(storage_key(&md, at, LAST_STEP, (netuid.get(),))?);
        }
        for netuid in registered {
            keys.push(storage_key(&md, at, REGISTERED_AT, (netuid.get(),))?);
        }
        let page = self.storage(at, StorageQuery::Keys(keys)).await?;
        let mut values = page.values();
        let ts = decode_timestamp(&md, at, &mut values)?;
        let last_step = netuids
            .iter()
            .map(|&netuid| {
                let bytes = values.next(at, LAST_STEP)?;
                let step: u64 = decode_declared(&md, at, SUBTENSOR, LAST_STEP, bytes)?;
                Ok((netuid, step))
            })
            .collect::<Result<Vec<_>, DecodeError>>()?;
        let registrations = registered
            .iter()
            .map(|&netuid| {
                let bytes = values.next(at, REGISTERED_AT)?;
                let block: u64 = decode_declared(&md, at, SUBTENSOR, REGISTERED_AT, bytes)?;
                let registered_block = BlockNumber::try_from(block)
                    .map_err(|e| DecodeError::state(at, Decodes::Storage, REGISTERED_AT, e))?;
                Ok(SubnetRegistration {
                    netuid,
                    registered_block,
                })
            })
            .collect::<Result<Vec<_>, DecodeError>>()?;

        let ran_epoch = epoch_netuids(at.number, &last_step);
        let mut dividends = Vec::new();
        for &netuid in &ran_epoch {
            dividends.extend(self.dividends(at, &md, netuid).await?);
        }
        dividends.sort_by_key(|d| (d.netuid, d.hotkey));
        self.add_stake_at_epoch(at, &md, &mut dividends).await?;

        Ok(Epochs {
            state: BlockState { at, ts },
            ran_epoch,
            dividends,
            registrations,
        })
    }

    async fn dividends(
        &self,
        at: BlockRef,
        md: &Metadata,
        netuid: NetUid,
    ) -> Result<Vec<EpochDividend>, ChainError> {
        let paid: Vec<((u16, Hotkey), u64)> =
            read_map(self, at, md, DIVIDENDS, (netuid.get(),)).await?;
        let rows = paid
            .into_iter()
            .filter(|&(_, dividend)| dividend != 0)
            .map(|((id, hotkey), dividend)| EpochDividend {
                netuid: NetUid::new(id),
                hotkey,
                dividend,
                stake_at_epoch: None,
            })
            .collect();
        Ok(rows)
    }

    async fn add_stake_at_epoch(
        &self,
        at: BlockRef,
        md: &Metadata,
        dividends: &mut [EpochDividend],
    ) -> Result<(), ChainError> {
        if dividends.is_empty() || !declares(md, Item::Storage(SUBTENSOR, STAKE_AT_EPOCH)) {
            return Ok(());
        }
        let keys = dividends
            .iter()
            .map(|d| storage_key(md, at, STAKE_AT_EPOCH, (*d.hotkey.bytes(), d.netuid.get())))
            .collect::<Result<Vec<_>, _>>()?;
        let page = self.storage(at, StorageQuery::Keys(keys)).await?;

        let mut values = page.values();
        for dividend in dividends {
            let bytes = values.next(at, STAKE_AT_EPOCH)?;
            dividend.stake_at_epoch =
                Some(decode_declared(md, at, SUBTENSOR, STAKE_AT_EPOCH, bytes)?);
        }
        Ok(())
    }
}
