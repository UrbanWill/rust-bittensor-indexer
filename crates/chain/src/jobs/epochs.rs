//! The `epochs` job: the dividends of every subnet that ran an epoch at one block.

use bt_domain::{
    Alpha, BlockNumber, BlockRef, BlockState, Declared, EpochDividend, Epochs, Hotkey, NetUid,
    SubnetRegistration, epoch_netuids,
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
    /// gives `Declared::Absent` for `ran_epoch` and no dividends, never an error and never an
    /// empty set. One that does not declare
    /// `TotalHotkeyAlphaLastEpoch` gives `None` for `stake_at_epoch`, never 0 (D6).
    ///
    /// The same request reads `NetworkRegisteredAt` of every subnet. An executing spec that does
    /// not declare it, or does not declare the items of an epoch, gives `Declared::Absent`, never a
    /// registration at block 0.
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
        let registered = declared && declares(&md, Item::Storage(SUBTENSOR, REGISTERED_AT));

        let now = timestamp_key(&md, at)?;
        let step_keys = netuids
            .iter()
            .map(|netuid| storage_key(&md, at, LAST_STEP, (netuid.get(),)))
            .collect::<Result<Vec<_>, _>>()?;
        let registered_keys = match registered {
            true => netuids
                .iter()
                .map(|netuid| storage_key(&md, at, REGISTERED_AT, (netuid.get(),)))
                .collect::<Result<Vec<_>, _>>()?,
            false => Vec::new(),
        };
        let keys = std::iter::once(now.clone())
            .chain(step_keys.iter().cloned())
            .chain(registered_keys.iter().cloned())
            .collect();
        let page = self.storage(at, StorageQuery::Keys(keys)).await?;
        let values = page.by_key();
        let ts = decode_timestamp(&md, at, &values, &now)?;
        let last_step = netuids
            .iter()
            .zip(&step_keys)
            .map(|(&netuid, key)| {
                let bytes = values.get(at, LAST_STEP, key)?;
                let step: u64 = decode_declared(&md, at, SUBTENSOR, LAST_STEP, bytes)?;
                Ok((netuid, step))
            })
            .collect::<Result<Vec<_>, DecodeError>>()?;
        let registrations = netuids
            .iter()
            .zip(&registered_keys)
            .map(|(&netuid, key)| {
                let bytes = values.get(at, REGISTERED_AT, key)?;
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
            ran_epoch: Declared::when(declared, ran_epoch),
            dividends,
            registrations: Declared::when(registered, registrations),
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
                dividend: Alpha::new(dividend),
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
        let page = self.storage(at, StorageQuery::Keys(keys.clone())).await?;

        let values = page.by_key();
        for (dividend, key) in dividends.iter_mut().zip(&keys) {
            let bytes = values.get(at, STAKE_AT_EPOCH, key)?;
            dividend.stake_at_epoch = Some(Alpha::new(decode_declared(
                md,
                at,
                SUBTENSOR,
                STAKE_AT_EPOCH,
                bytes,
            )?));
        }
        Ok(())
    }
}
