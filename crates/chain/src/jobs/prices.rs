//! The `prices` job: every subnet's price and reserves at one block.

use bt_domain::{
    BlockRef, NetUid, PricePoint, PriceSource, Prices, Rao, SpecVersion, storage_price,
};
use subxt::Metadata;
use subxt::ext::frame_decode::storage::{
    decode_storage_key, decode_storage_key_values, encode_storage_key,
};
use subxt::ext::scale_decode::IntoVisitor;

use crate::decode::{decode_timestamp, decode_value, state_error, timestamp_key};
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes, Item, StorageQuery, declares};

const PALLET: &str = "SubtensorModule";
/// The node rejects a `state_getKeysPaged` count above 1000.
const PAGE: u32 = 1000;
const RESERVE_ITEMS: [&str; 4] = [
    "SubnetTAO",
    "SubnetAlphaIn",
    "SubnetAlphaOut",
    "SubnetVolume",
];

/// Picks the price era from what `api_md` declares, never from a spec number.
///
/// `api_md` is the `Decodes::RuntimeApi` metadata.
pub fn price_source(api_md: &Metadata) -> PriceSource {
    if declares(
        api_md,
        Item::Api("SwapRuntimeApi", "current_alpha_price_all"),
    ) {
        PriceSource::AllSubnetsApi
    } else if declares(api_md, Item::Api("SwapRuntimeApi", "current_alpha_price")) {
        PriceSource::PerSubnetApi
    } else {
        PriceSource::StorageMath
    }
}

/// One subnet's reserves, decoded from storage.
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

        let reserves_declared = RESERVE_ITEMS
            .iter()
            .all(|item| declares(&md, Item::Storage(PALLET, item)));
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
            for item in RESERVE_ITEMS {
                keys.push(
                    encode_storage_key(PALLET, item, (netuid.get(),), &*md, md.types())
                        .map_err(|e| fail(item, Box::new(e)))?,
                );
            }
        }
        let page = self.storage(at, StorageQuery::Keys(keys)).await?;

        let mut values = page.entries.iter().map(|(_, v)| v.as_deref());
        let ts = decode_timestamp(&md, at, spec, values.next().flatten())?;
        let mut reserves = Vec::with_capacity(netuids.len());
        for netuid in netuids {
            // The fields read in the order of `RESERVE_ITEMS`, the order of the keys.
            reserves.push(Reserves {
                netuid,
                tao: Rao::new(reserve(&md, at, "SubnetTAO", &mut values)?),
                alpha_in: reserve(&md, at, "SubnetAlphaIn", &mut values)?,
                alpha_out: reserve(&md, at, "SubnetAlphaOut", &mut values)?,
                volume: reserve(&md, at, "SubnetVolume", &mut values)?,
            });
        }

        let points = match source {
            PriceSource::StorageMath => reserves
                .iter()
                .map(|r| storage_math_point(at, r))
                .collect::<Result<Vec<_>, _>>()?,
            PriceSource::PerSubnetApi | PriceSource::AllSubnetsApi => todo!("step 8"),
        };

        Ok(Prices {
            state: bt_domain::BlockState { at, ts },
            source,
            points,
        })
    }

    /// Reads the subnets in `NetworksAdded`, without root, sorted by netuid.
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
                if id != 0 {
                    netuids.push(NetUid::new(id));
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

/// Decodes the next value of the keys read as the reserve item `entry`.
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

/// Computes one subnet's price from its reserves.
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
