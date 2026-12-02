//! The `prices` job: every subnet's price and reserves at one block.

use bt_domain::{
    BlockRef, NetUid, PricePoint, PriceSource, Prices, Rao, SpecVersion, storage_price,
};
use std::collections::BTreeMap;
use subxt::Metadata;
use subxt::ext::frame_decode::storage::{
    decode_storage_key, decode_storage_key_values, encode_storage_key,
};
use subxt::ext::scale_decode::IntoVisitor;

use crate::decode::{decode_timestamp, decode_value, state_error, timestamp_key};
use crate::runtime_api::{decode_call, encode_call};
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes, Item, StorageQuery, declares};

const PALLET: &str = "SubtensorModule";
/// The node rejects a `state_getKeysPaged` count above 1000.
const PAGE: u32 = 1000;
const SWAP_API: &str = "SwapRuntimeApi";
const PRICE: &str = "current_alpha_price";
const PRICE_ALL: &str = "current_alpha_price_all";

#[derive(Clone, Copy)]
enum Reserve {
    Tao,
    AlphaIn,
    AlphaOut,
    Volume,
    TaoProvided,
    AlphaInProvided,
}

impl Reserve {
    const BASE: [Self; 4] = [Self::Tao, Self::AlphaIn, Self::AlphaOut, Self::Volume];
    const PROVIDED: [Self; 2] = [Self::TaoProvided, Self::AlphaInProvided];

    fn entry(self) -> &'static str {
        match self {
            Self::Tao => "SubnetTAO",
            Self::AlphaIn => "SubnetAlphaIn",
            Self::AlphaOut => "SubnetAlphaOut",
            Self::Volume => "SubnetVolume",
            Self::TaoProvided => "SubnetTaoProvided",
            Self::AlphaInProvided => "SubnetAlphaInProvided",
        }
    }
}

/// Picks the price era from what `api_md` declares, never from a spec number.
///
/// `api_md` is the `Decodes::RuntimeApi` metadata.
pub fn price_source(api_md: &Metadata) -> PriceSource {
    if declares(api_md, Item::Api(SWAP_API, PRICE_ALL)) {
        PriceSource::AllSubnetsApi
    } else if declares(api_md, Item::Api(SWAP_API, PRICE)) {
        PriceSource::PerSubnetApi
    } else {
        PriceSource::StorageMath
    }
}

struct Reserves {
    netuid: NetUid,
    tao: Rao,
    alpha_in: u64,
    alpha_out: u64,
    volume: u128,
}

impl Reserves {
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

impl<S: BlockSource> Chain<S> {
    /// Reads every subnet's price and reserves at `at`.
    pub async fn prices(&self, at: BlockRef) -> Result<Prices, ChainError> {
        let (_, api_md) = self.metadata(at, Decodes::RuntimeApi).await?;
        let source = price_source(&api_md);
        let (spec, md) = self.metadata(at, Decodes::Storage).await?;

        let declared = |items: &[Reserve]| {
            items
                .iter()
                .all(|item| declares(&md, Item::Storage(PALLET, item.entry())))
        };
        let reserves_declared = declared(&Reserve::BASE);
        let mut items = Reserve::BASE.to_vec();
        if declared(&Reserve::PROVIDED) {
            items.extend(Reserve::PROVIDED);
        }
        let netuids = if reserves_declared {
            self.netuids(at, spec, &md).await?
        } else {
            Vec::new()
        };

        let fail = |item: &'static str, e: Box<dyn std::error::Error + Send + Sync>| {
            ChainError::Decode(state_error(at, spec, item, e))
        };
        let mut keys = vec![timestamp_key(&md, at, spec)?];
        for netuid in &netuids {
            for item in &items {
                keys.push(
                    encode_storage_key(PALLET, item.entry(), (netuid.get(),), &*md, md.types())
                        .map_err(|e| fail(item.entry(), Box::new(e)))?,
                );
            }
        }
        let page = self.storage(at, StorageQuery::Keys(keys)).await?;

        let mut values = page.entries.iter().map(|(_, v)| v.as_deref());
        let ts = decode_timestamp(&md, at, spec, values.next().flatten())?;
        let mut reserves = Vec::with_capacity(netuids.len());
        for netuid in netuids {
            reserves.push(read_reserves(&md, at, netuid, &items, &mut values)?);
        }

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
            state: bt_domain::BlockState { at, ts },
            source,
            points,
        })
    }

    async fn netuids(
        &self,
        at: BlockRef,
        spec: SpecVersion,
        md: &Metadata,
    ) -> Result<Vec<NetUid>, ChainError> {
        let fail = |e: Box<dyn std::error::Error + Send + Sync>| {
            ChainError::Decode(state_error(at, spec, "NetworksAdded", e))
        };
        let prefix = encode_storage_key(PALLET, "NetworksAdded", (), md, md.types())
            .map_err(|e| fail(Box::new(e)))?;

        let mut netuids = Vec::new();
        let mut start = None;
        loop {
            let page = self
                .storage(
                    at,
                    StorageQuery::Prefix {
                        prefix: prefix.clone(),
                        start: start.take(),
                        page: PAGE,
                    },
                )
                .await?;
            let full = page.entries.len() >= usize::try_from(PAGE).unwrap_or(usize::MAX);

            for (key, value) in &page.entries {
                let added: bool = decode_value(md, at, PALLET, "NetworksAdded", value.as_deref())?
                    .ok_or_else(|| fail("NetworksAdded is not declared".into()))?;
                if !added {
                    continue;
                }
                let parts =
                    decode_storage_key(PALLET, "NetworksAdded", &mut &**key, md, md.types())
                        .map_err(|e| fail(Box::new(e)))?;
                let (id,) = decode_storage_key_values::<(u16,), _>(key, &parts, md.types())
                    .map_err(|e| fail(Box::new(e)))?;
                let netuid = NetUid::new(id);
                if netuid != NetUid::ROOT {
                    netuids.push(netuid);
                }
            }

            match page.entries.last() {
                Some((last, _)) if full => start = Some(last.clone()),
                _ => break,
            }
        }
        netuids.sort();
        Ok(netuids)
    }
}

fn read_reserves<'a>(
    md: &Metadata,
    at: BlockRef,
    netuid: NetUid,
    items: &[Reserve],
    values: &mut impl Iterator<Item = Option<&'a [u8]>>,
) -> Result<Reserves, DecodeError> {
    let mut r = Reserves {
        netuid,
        tao: Rao::new(0),
        alpha_in: 0,
        alpha_out: 0,
        volume: 0,
    };
    for item in items {
        let entry = item.entry();
        match item {
            Reserve::Volume => r.volume = reserve(md, at, entry, values)?,
            Reserve::AlphaOut => r.alpha_out = reserve(md, at, entry, values)?,
            Reserve::Tao | Reserve::TaoProvided => {
                let sum = r.tao.get().checked_add(reserve(md, at, entry, values)?);
                r.tao = Rao::new(sum.ok_or_else(|| overflow(at, entry))?);
            }
            Reserve::AlphaIn | Reserve::AlphaInProvided => {
                let sum = r.alpha_in.checked_add(reserve(md, at, entry, values)?);
                r.alpha_in = sum.ok_or_else(|| overflow(at, entry))?;
            }
        }
    }
    Ok(r)
}

fn overflow(at: BlockRef, entry: &'static str) -> DecodeError {
    state_error(
        at,
        at.spec.executed_by,
        entry,
        "reserve sum overflows u64".into(),
    )
}

fn reserve<'a, T: IntoVisitor>(
    md: &Metadata,
    at: BlockRef,
    entry: &'static str,
    values: &mut impl Iterator<Item = Option<&'a [u8]>>,
) -> Result<T, DecodeError> {
    let fail = |reason: &str| state_error(at, at.spec.executed_by, entry, reason.into());
    let bytes = values
        .next()
        .ok_or_else(|| fail("the node returned fewer values than keys"))?;
    decode_value(md, at, PALLET, entry, bytes)?.ok_or_else(|| fail("item is not declared"))
}

fn storage_math_point(at: BlockRef, reserves: &Reserves) -> Result<PricePoint, DecodeError> {
    let price = storage_price(reserves.tao, reserves.alpha_in).ok_or_else(|| {
        state_error(
            at,
            at.spec.executed_by,
            "SubnetAlphaIn",
            "price does not fit u64".into(),
        )
    })?;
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
        .filter(|&(netuid, _)| netuid != NetUid::ROOT)
        .collect())
}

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
                state_error(
                    at,
                    at.spec.state,
                    method,
                    format!("no price for netuid {}", r.netuid.get()).into(),
                )
            })?;
            Ok(r.point(*price))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::{BlockHash, BlockNumber, SpecAt};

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
            alpha_in: 7,
            alpha_out: 8,
            volume: 9,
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
    fn reserves_without_a_price_fail() {
        let reserves = [reserves(1, 100), reserves(2, 200)];
        let err = pair_prices(AT, PRICE_ALL, &reserves, &[price(1, 10)]).unwrap_err();
        assert_eq!(err.spec, AT.spec.state);
        assert_eq!(err.item, PRICE_ALL);
    }
}
