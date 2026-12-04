//! Reads a block's raw events and decodes them with the spec that executed the block (D6).

use bt_domain::{BlockNumber, BlockRef, Coldkey, Hotkey, SpecVersion};
use scale_decode::DecodeAsType;
use subxt::client::OfflineClient;
use subxt::config::Config;
use subxt::events::Event;
use subxt::ext::frame_decode::storage::encode_storage_key;

use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes, StorageQuery, Subtensor};

const SUBTENSOR: &str = "SubtensorModule";
const STAKE_ADDED: &str = "StakeAdded";

/// `StakeAdded` up to spec 257: coldkey, hotkey, TAO staked, alpha received, netuid.
#[derive(DecodeAsType)]
struct StakeAddedV233(Coldkey, Hotkey, u64, u64, u16);

/// `StakeAdded` from spec 257, which appends the fee.
#[derive(DecodeAsType)]
struct StakeAddedV257(Coldkey, Hotkey, u64, u64, u16, u64);

/// A stake added to a hotkey on one subnet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StakeAdded {
    /// The account the TAO came from.
    pub coldkey: Coldkey,
    /// The hotkey staked to.
    pub hotkey: Hotkey,
    /// The TAO staked, in rao.
    pub tao: u64,
    /// The alpha received.
    pub alpha: u64,
    /// The subnet.
    pub netuid: u16,
    /// The fee charged, from spec 257. `None` before it.
    pub fee: Option<u64>,
}

impl From<StakeAddedV233> for StakeAdded {
    fn from(StakeAddedV233(coldkey, hotkey, tao, alpha, netuid): StakeAddedV233) -> Self {
        Self {
            coldkey,
            hotkey,
            tao,
            alpha,
            netuid,
            fee: None,
        }
    }
}

impl From<StakeAddedV257> for StakeAdded {
    fn from(StakeAddedV257(coldkey, hotkey, tao, alpha, netuid, fee): StakeAddedV257) -> Self {
        Self {
            coldkey,
            hotkey,
            tao,
            alpha,
            netuid,
            fee: Some(fee),
        }
    }
}

/// Decodes one `StakeAdded` of block `n` in the shape of the spec that executed it.
fn stake_added(
    event: &Event<'_, Subtensor>,
    n: BlockNumber,
    executed_by: SpecVersion,
) -> Result<StakeAdded, DecodeError> {
    match executed_by.get() {
        ..257 => event
            .decode_fields_unchecked_as::<StakeAddedV233>()
            .map(StakeAdded::from),
        _ => event
            .decode_fields_unchecked_as::<StakeAddedV257>()
            .map(StakeAdded::from),
    }
    .map_err(|e| DecodeError::event(n, executed_by, STAKE_ADDED, e))
}

/// Decodes every `StakeAdded` of block `n` from its raw `System.Events` value.
///
/// `cfg` must hold the metadata of the spec that executed `n`. Any event that does not decode
/// with it is an error, `StakeAdded` or not, since a wrong layout shifts every event after it.
pub fn stake_added_at(
    cfg: Subtensor,
    n: BlockNumber,
    raw_events: Vec<u8>,
) -> Result<Vec<StakeAdded>, DecodeError> {
    let Some((spec, _)) = cfg.spec_and_transaction_version_for_block_number(n.into()) else {
        return Err(DecodeError::event(
            n,
            SpecVersion::new(0),
            STAKE_ADDED,
            format!("no spec in the version table executed block {n}"),
        ));
    };
    let spec = SpecVersion::new(spec);
    let client = OfflineClient::new_with_config(cfg);
    let at = client
        .at_block(n)
        .map_err(|e| DecodeError::event(n, spec, STAKE_ADDED, e))?;

    let mut stakes = Vec::new();
    for event in at.events().from_bytes(raw_events).iter() {
        let event = event.map_err(|e| DecodeError::event(n, spec, STAKE_ADDED, e))?;
        if event.pallet_name() == SUBTENSOR && event.event_name() == STAKE_ADDED {
            stakes.push(stake_added(&event, n, spec)?);
        }
    }
    Ok(stakes)
}

impl<S: BlockSource> Chain<S> {
    /// Reads the raw SCALE value of `System.Events` at `at`. A block with no stored events gives
    /// an empty `Vec`, which decodes as no events.
    pub async fn raw_events(&self, at: BlockRef) -> Result<Vec<u8>, ChainError> {
        let (_, md) = self.metadata(at, Decodes::Storage).await?;
        let key = encode_storage_key("System", "Events", (), &*md, md.types())
            .map_err(|e| DecodeError::state(at, Decodes::Storage, "Events", e))?;
        let page = self.storage(at, StorageQuery::Keys(vec![key])).await?;
        let value = page.values().next(at, "Events")?;
        Ok(value.map(<[u8]>::to_vec).unwrap_or_default())
    }
}
