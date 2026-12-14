//! The `prices` job: every subnet's price and reserves at one block.

use bt_domain::{
    Alpha, BlockRef, BlockState, NetUid, PricePoint, PriceSource, Prices, Rao, RaoSum, Timestamp,
    storage_price,
};
use std::collections::BTreeMap;
use subxt::Metadata;
use subxt::ext::scale_decode::IntoVisitor;

use crate::decode::{decode_declared, decode_timestamp, storage_key, timestamp_key};
use crate::items::SUBTENSOR;
use crate::runtime_api::{decode_call, encode_call};
use crate::source::ByKey;
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes, Item, StorageQuery, declares};

const TAO: &str = "SubnetTAO";
const ALPHA_IN: &str = "SubnetAlphaIn";
const ALPHA_OUT: &str = "SubnetAlphaOut";
const VOLUME: &str = "SubnetVolume";
const TAO_PROVIDED: &str = "SubnetTaoProvided";
const ALPHA_IN_PROVIDED: &str = "SubnetAlphaInProvided";
const BASE: [&str; 4] = [TAO, ALPHA_IN, ALPHA_OUT, VOLUME];
const WITH_PROVIDED: [&str; 6] = [
    TAO,
    ALPHA_IN,
    ALPHA_OUT,
    VOLUME,
    TAO_PROVIDED,
    ALPHA_IN_PROVIDED,
];

const SWAP_API: &str = "SwapRuntimeApi";
const PRICE: &str = "current_alpha_price";
const PRICE_ALL: &str = "current_alpha_price_all";

/// Picks the price era from what `api_md` declares, never from a spec number.
///
/// `api_md` is the `Decodes::RuntimeApi` metadata.
pub(crate) fn price_source(api_md: &Metadata) -> PriceSource {
    if declares(api_md, Item::Api(SWAP_API, PRICE_ALL)) {
        PriceSource::AllSubnetsApi
    } else if declares(api_md, Item::Api(SWAP_API, PRICE)) {
        PriceSource::PerSubnetApi
    } else {
        PriceSource::StorageMath
    }
}

#[derive(Debug)]
struct Reserves {
    netuid: NetUid,
    tao: Rao,
    alpha_in: Alpha,
    alpha_out: Alpha,
    volume: RaoSum,
}

impl Reserves {
    fn add_provided(self, at: BlockRef, tao: Rao, alpha_in: Alpha) -> Result<Self, DecodeError> {
        let sum = |plain: u64, provided: u64, entry: &'static str| {
            plain.checked_add(provided).ok_or_else(|| {
                DecodeError::state(at, Decodes::Storage, entry, "reserve sum overflows u64")
            })
        };
        Ok(Self {
            tao: Rao::new(sum(self.tao.get(), tao.get(), TAO_PROVIDED)?),
            alpha_in: Alpha::new(sum(self.alpha_in.get(), alpha_in.get(), ALPHA_IN_PROVIDED)?),
            ..self
        })
    }

    fn point(&self, price: Rao) -> PricePoint {
        PricePoint {
            netuid: self.netuid,
            price,
            tao_reserve: self.tao,
            alpha_reserve: self.alpha_in,
            alpha_out: self.alpha_out,
            lifetime_volume: self.volume,
        }
    }
}

fn reserve_items(md: &Metadata) -> &'static [&'static str] {
    let declared = |items: &[&'static str]| {
        items
            .iter()
            .all(|&entry| declares(md, Item::Storage(SUBTENSOR, entry)))
    };
    if declared(&WITH_PROVIDED) {
        &WITH_PROVIDED
    } else if declared(&BASE) {
        &BASE
    } else {
        &[]
    }
}

impl<S: BlockSource> Chain<S> {
    /// Reads every subnet's price and reserves at `at`.
    pub async fn prices(&self, at: BlockRef) -> Result<Prices, ChainError> {
        let (_, api_md) = self.metadata(at, Decodes::RuntimeApi).await?;
        let source = price_source(&api_md);
        let (ts, reserves) = self.reserves(at).await?;

        let points = match source {
            PriceSource::StorageMath => reserves
                .iter()
                .map(|r| storage_math_point(at, r))
                .collect::<Result<Vec<_>, _>>()?,
            PriceSource::PerSubnetApi => {
                let netuids: Vec<NetUid> = reserves.iter().map(|r| r.netuid).collect();
                let prices = per_subnet_prices(self, at, &api_md, &netuids).await?;
                pair_prices(at, PRICE, &reserves, &prices)?
            }
            PriceSource::AllSubnetsApi => {
                let prices = all_subnet_prices(self, at, &api_md).await?;
                pair_prices(at, PRICE_ALL, &reserves, &prices)?
            }
        };

        Ok(Prices {
            state: BlockState { at, ts },
            source,
            points,
        })
    }

    /// Reads `Timestamp.Now` and every subnet's reserves in one `state_queryStorageAt`.
    ///
    /// An executing spec that does not declare the reserve items gives no reserves, never zeros (D6).
    async fn reserves(&self, at: BlockRef) -> Result<(Timestamp, Vec<Reserves>), ChainError> {
        let (_, md) = self.metadata(at, Decodes::Storage).await?;
        let items = reserve_items(&md);
        let netuids = if items.is_empty() {
            Vec::new()
        } else {
            self.netuids(at, &md).await?
        };

        let now = timestamp_key(&md, at)?;
        let mut keys = vec![now.clone()];
        for netuid in &netuids {
            for &entry in items {
                keys.push(storage_key(&md, at, entry, (netuid.get(),))?);
            }
        }
        let page = self.storage(at, StorageQuery::Keys(keys)).await?;

        let values = page.by_key();
        let ts = decode_timestamp(&md, at, &values, &now)?;
        let reserves = netuids
            .into_iter()
            .map(|netuid| read_reserves(&md, at, netuid, items, &values))
            .collect::<Result<_, _>>()?;
        Ok((ts, reserves))
    }
}

fn read_reserves(
    md: &Metadata,
    at: BlockRef,
    netuid: NetUid,
    items: &[&'static str],
    values: &ByKey<'_>,
) -> Result<Reserves, DecodeError> {
    let read = items
        .iter()
        .map(|&entry| {
            let key = storage_key(md, at, entry, (netuid.get(),))?;
            Ok((entry, values.get(at, entry, &key)?))
        })
        .collect::<Result<Vec<_>, DecodeError>>()?;

    let reserves = Reserves {
        netuid,
        tao: Rao::new(reserve(md, at, TAO, &read)?),
        alpha_in: Alpha::new(reserve(md, at, ALPHA_IN, &read)?),
        alpha_out: Alpha::new(reserve(md, at, ALPHA_OUT, &read)?),
        volume: RaoSum::new(reserve(md, at, VOLUME, &read)?),
    };
    if !items.contains(&TAO_PROVIDED) {
        return Ok(reserves);
    }
    let tao = Rao::new(reserve(md, at, TAO_PROVIDED, &read)?);
    let alpha_in = Alpha::new(reserve(md, at, ALPHA_IN_PROVIDED, &read)?);
    reserves.add_provided(at, tao, alpha_in)
}

fn reserve<T: IntoVisitor>(
    md: &Metadata,
    at: BlockRef,
    entry: &'static str,
    read: &[(&'static str, Option<&[u8]>)],
) -> Result<T, DecodeError> {
    let (_, bytes) = read
        .iter()
        .find(|(item, _)| *item == entry)
        .ok_or_else(|| {
            DecodeError::state(
                at,
                Decodes::Storage,
                entry,
                "the read did not ask for this item",
            )
        })?;
    decode_declared(md, at, SUBTENSOR, entry, *bytes)
}

fn storage_math_point(at: BlockRef, reserves: &Reserves) -> Result<PricePoint, DecodeError> {
    let price = storage_price(reserves.tao, reserves.alpha_in)
        .ok_or_else(|| DecodeError::state(at, Decodes::Storage, ALPHA_IN, "price overflows u64"))?;
    Ok(reserves.point(price))
}

async fn per_subnet_prices<S: BlockSource>(
    chain: &Chain<S>,
    at: BlockRef,
    md: &Metadata,
    netuids: &[NetUid],
) -> Result<Vec<(NetUid, Rao)>, ChainError> {
    let mut prices = Vec::with_capacity(netuids.len());
    for &netuid in netuids {
        let call = encode_call(md, at, SWAP_API, PRICE, (netuid.get(),))?;
        let bytes = chain.runtime_api(at, call).await?;
        let price: u64 = decode_call(md, at, SWAP_API, PRICE, &bytes)?;
        prices.push((netuid, Rao::new(price)));
    }
    Ok(prices)
}

async fn all_subnet_prices<S: BlockSource>(
    chain: &Chain<S>,
    at: BlockRef,
    md: &Metadata,
) -> Result<Vec<(NetUid, Rao)>, ChainError> {
    let call = encode_call(md, at, SWAP_API, PRICE_ALL, ())?;
    let bytes = chain.runtime_api(at, call).await?;
    let all: Vec<(u16, u64)> = decode_call(md, at, SWAP_API, PRICE_ALL, &bytes)?;
    Ok(all
        .into_iter()
        .map(|(netuid, price)| (NetUid::new(netuid), Rao::new(price)))
        .collect())
}

/// Gives each subnet that has reserves its price from `method`.
///
/// A price for a netuid with no reserves, such as root, is dropped. Reserves with no price are an error.
fn pair_prices(
    at: BlockRef,
    method: &'static str,
    reserves: &[Reserves],
    prices: &[(NetUid, Rao)],
) -> Result<Vec<PricePoint>, DecodeError> {
    let prices: BTreeMap<NetUid, Rao> = prices.iter().copied().collect();
    reserves
        .iter()
        .map(|r| {
            let price = prices.get(&r.netuid).ok_or_else(|| {
                DecodeError::state(
                    at,
                    Decodes::RuntimeApi,
                    method,
                    format!("no price for netuid {}", r.netuid),
                )
            })?;
            Ok(r.point(*price))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::{BlockHash, BlockNumber, SpecAt, SpecVersion};

    const AT: BlockRef = BlockRef {
        number: BlockNumber::new(7_782_857),
        hash: BlockHash([0; 32]),
        spec: SpecAt {
            executed_by: SpecVersion::new(390),
            state: SpecVersion::new(391),
        },
    };

    fn reserves(netuid: u16, tao: u64) -> Reserves {
        Reserves {
            netuid: NetUid::new(netuid),
            tao: Rao::new(tao),
            alpha_in: Alpha::new(7),
            alpha_out: Alpha::new(8),
            volume: RaoSum::new(9),
        }
    }

    fn price(netuid: u16, price: u64) -> (NetUid, Rao) {
        (NetUid::new(netuid), Rao::new(price))
    }

    #[test]
    fn prices_pair_with_reserves_by_netuid() {
        let reserves = [reserves(1, 100), reserves(2, 200)];
        let prices = [price(2, 20), price(1, 10)];
        let points = pair_prices(AT, PRICE_ALL, &reserves, &prices).unwrap();
        let paired: Vec<_> = points
            .iter()
            .map(|p| (p.netuid.get(), p.price.get(), p.tao_reserve.get()))
            .collect();
        assert_eq!(paired, [(1, 10, 100), (2, 20, 200)]);
    }

    #[test]
    fn a_price_without_reserves_is_dropped() {
        let reserves = [reserves(1, 100)];
        let prices = [price(0, 1_000_000_000), price(1, 10), price(5, 50)];
        let points = pair_prices(AT, PRICE_ALL, &reserves, &prices).unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points.first().map(|p| p.netuid.get()), Some(1));
    }

    #[test]
    fn provided_reserves_add_to_the_plain_reserves() {
        let r = reserves(1, 100)
            .add_provided(AT, Rao::new(5), Alpha::new(3))
            .unwrap();
        assert_eq!(
            (
                r.tao.get(),
                r.alpha_in.get(),
                r.alpha_out.get(),
                r.volume.get()
            ),
            (105, 10, 8, 9)
        );
    }

    #[test]
    fn a_provided_sum_that_overflows_fails() {
        let err = reserves(1, u64::MAX)
            .add_provided(AT, Rao::new(1), Alpha::ZERO)
            .unwrap_err();
        assert_eq!(err.item, TAO_PROVIDED);
        assert_eq!(err.spec, AT.spec.executed_by);
    }

    #[test]
    fn reserves_without_a_price_fail() {
        let reserves = [reserves(1, 100), reserves(2, 200)];
        let err = pair_prices(AT, PRICE_ALL, &reserves, &[price(1, 10)]).unwrap_err();
        assert_eq!(err.spec, AT.spec.state);
        assert_eq!(err.item, PRICE_ALL);
    }
}
