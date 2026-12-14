//! The `baskets` job: every validator basket and its rate at one block.

use bt_domain::{BasketSnapshot, Baskets, BlockRef, BlockState, Declared, Hotkey, Rao};
use scale_decode::DecodeAsType;

use crate::decode::{decode_timestamp, decode_value, storage_key, timestamp_key};
use crate::items::SUBTENSOR;
use crate::runtime_api::{decode_call, encode_call};
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes, Item, StorageQuery, declares};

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
    /// spec's (D6). A state spec that does not declare the API gives `Declared::Absent`, never an
    /// error and never an empty set. An executing spec that does not declare
    /// `BasketRate` gives `None` for `rate_bits`.
    pub async fn baskets(&self, at: BlockRef) -> Result<Baskets, ChainError> {
        let (_, api_md) = self.metadata(at, Decodes::RuntimeApi).await?;
        let summaries = if declares(&api_md, Item::Api(BASKET_API, ALL_BASKETS)) {
            let call = encode_call(&api_md, at, BASKET_API, ALL_BASKETS, ())?;
            let bytes = self.runtime_api(at, call).await?;
            let mut summaries: Vec<BasketSummary> =
                decode_call(&api_md, at, BASKET_API, ALL_BASKETS, &bytes)?;
            summaries.sort_by_key(|s| s.hotkey);
            Declared::Present(summaries)
        } else {
            Declared::Absent
        };

        let (_, md) = self.metadata(at, Decodes::Storage).await?;
        let rate_declared = declares(&md, Item::Storage(SUBTENSOR, RATE));
        let now = timestamp_key(&md, at)?;
        let mut rate_keys = Vec::new();
        if rate_declared {
            for summary in summaries.present().into_iter().flatten() {
                rate_keys.push(storage_key(&md, at, RATE, (*summary.hotkey.bytes(),))?);
            }
        }
        let keys = std::iter::once(now.clone())
            .chain(rate_keys.iter().cloned())
            .collect();
        let page = self.storage(at, StorageQuery::Keys(keys)).await?;

        let values = page.by_key();
        let ts = decode_timestamp(&md, at, &values, &now)?;
        let baskets = match summaries {
            Declared::Absent => Declared::Absent,
            Declared::Present(summaries) => Declared::Present(
                summaries
                    .iter()
                    .enumerate()
                    .map(|(i, summary)| {
                        let rate_bits = match rate_keys.get(i) {
                            Some(key) => {
                                decode_value(&md, at, SUBTENSOR, RATE, values.get(at, RATE, key)?)?
                            }
                            None => None,
                        };
                        Ok(BasketSnapshot {
                            hotkey: summary.hotkey,
                            nav_tao: Rao::new(summary.nav_tao),
                            shares: summary.shares,
                            rate_bits,
                        })
                    })
                    .collect::<Result<Vec<_>, DecodeError>>()?,
            ),
        };

        Ok(Baskets {
            state: BlockState { at, ts },
            baskets,
        })
    }
}
