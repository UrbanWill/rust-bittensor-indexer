//! The `baskets` job: every validator basket and its rate at one block.

use bt_domain::{BasketSnapshot, Baskets, BlockRef, BlockState, Hotkey, Rao};
use scale_decode::DecodeAsType;
use subxt::ext::frame_decode::storage::encode_storage_key;

use crate::decode::{decode_timestamp, decode_value, timestamp_key};
use crate::runtime_api::{decode_call, encode_call};
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes, Item, StorageQuery, declares};

const PALLET: &str = "SubtensorModule";
const RATE: &str = "BasketRate";
const BASKET_API: &str = "BetaBasketRuntimeApi";
const ALL_BASKETS: &str = "get_all_validator_baskets";

/// One basket as the runtime API returns it. It has no `weights`, which only specs 441 to 459
/// return, so one struct decodes both shapes. Only the fields the job keeps are read.
#[derive(DecodeAsType)]
#[expect(
    dead_code,
    reason = "the fields name the API's shape, and the job keeps three"
)]
struct BasketSummary {
    hotkey: Hotkey,
    nav_tao: u64,
    spot_nav_tao: u64,
    shares: u64,
    deposited_tao: u64,
    redeemed_tao: u64,
    holdings: Vec<BasketHolding>,
}

#[derive(DecodeAsType)]
#[expect(
    dead_code,
    reason = "the fields name the API's shape, and the job reads none"
)]
struct BasketHolding {
    netuid: u16,
    alpha: u64,
    spot_tao: u64,
    realizable_tao: u64,
}

impl<S: BlockSource> Chain<S> {
    /// Reads every validator basket and its `BasketRate` at `at`, sorted by hotkey.
    ///
    /// The API result decodes with the state spec's metadata and the rates with the executing
    /// spec's (D6). A state spec that does not declare the API gives no baskets, never an error,
    /// as `prices` gives no points without reserves. An executing spec that does not declare
    /// `BasketRate` gives `None` for `rate_bits`.
    pub async fn baskets(&self, at: BlockRef) -> Result<Baskets, ChainError> {
        let (_, api_md) = self.metadata(at, Decodes::RuntimeApi).await?;
        let mut summaries = if declares(&api_md, Item::Api(BASKET_API, ALL_BASKETS)) {
            let call = encode_call(&api_md, at, BASKET_API, ALL_BASKETS, ())?;
            let bytes = self.runtime_api(at, call).await?;
            decode_call::<Vec<BasketSummary>>(&api_md, at, BASKET_API, ALL_BASKETS, &bytes)?
        } else {
            Vec::new()
        };
        summaries.sort_by_key(|s| s.hotkey);

        let (_, md) = self.metadata(at, Decodes::Storage).await?;
        let rate_declared = declares(&md, Item::Storage(PALLET, RATE));
        let mut keys = vec![timestamp_key(&md, at)?];
        if rate_declared {
            for summary in &summaries {
                keys.push(
                    encode_storage_key(PALLET, RATE, (*summary.hotkey.bytes(),), &*md, md.types())
                        .map_err(|e| DecodeError::state(at, Decodes::Storage, RATE, e))?,
                );
            }
        }
        let page = self.storage(at, StorageQuery::Keys(keys)).await?;

        let mut values = page.values();
        let ts = decode_timestamp(&md, at, &mut values)?;
        let baskets = summaries
            .iter()
            .map(|summary| {
                let rate_bits = if rate_declared {
                    decode_value(&md, at, PALLET, RATE, values.next(at, RATE)?)?
                } else {
                    None
                };
                Ok(BasketSnapshot {
                    hotkey: summary.hotkey,
                    nav_tao: Rao::new(summary.nav_tao),
                    shares: summary.shares,
                    rate_bits,
                })
            })
            .collect::<Result<Vec<_>, DecodeError>>()?;

        Ok(Baskets {
            state: BlockState { at, ts },
            baskets,
        })
    }
}
