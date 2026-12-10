//! `/pools`, compared at the newest of our recent blocks that holds the squid's pools.

use super::client::{Api, Body};
use super::compare::{Diff, Reply};
use super::deviation::DeviationContext;
use super::{At, Exchange, Outcome, RouteReport, Rows, compare};
use bt_api::PoolDto;
use bt_domain::BlockNumber;
use bt_store::{PoolTotals, Store, StoreError};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const ROUTE: &str = "pools";

/// How many of our newest blocks may hold the squid's pools.
const RECENT_BLOCKS: u32 = 100;

/// Rows by netuid, ordered by netuid.
const ROWS: Rows = Rows {
    key: &["netuid"],
    // The keys of the `pool` schema in `tests/compat/tda-schemas.mjs`.
    keep: &[
        "netuid",
        "total_tao",
        "total_alpha",
        "price",
        "price_change_1_day",
        "market_cap",
        "tao_volume_24_hr",
    ],
    apy: &[],
    sort: "netuid",
};

/// One subnet's `(netuid, total_tao, total_alpha)`.
type Totals = (u64, u128, u128);

/// Fetches the squid's `/pools` and reads our recent blocks at once, then compares the squid's
/// body with ours at the newest block that holds the same pools.
pub(super) async fn diff(store: &Store, squid: &Api) -> anyhow::Result<RouteReport> {
    let (theirs, candidates) = tokio::join!(
        squid.rows(ROUTE, Body::Array),
        store.recent_pool_totals(RECENT_BLOCKS)
    );
    let candidates = candidates?;
    let theirs = match theirs {
        Ok(rows) => rows,
        Err(reply) => {
            return Ok(unaligned(Diff::Status {
                route: ROUTE,
                key: String::new(),
                ours: Reply::Rows,
                theirs: reply,
            }));
        }
    };
    let Some(block) = align_pools(&candidates, &theirs) else {
        return Ok(unaligned(Diff::Unaligned { route: ROUTE }));
    };

    let ours = pools_at(store, block)
        .await?
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()?;

    let exchange = Exchange {
        key: String::new(),
        ours: Ok(ours),
        theirs: Ok(theirs),
    };
    let (diffs, deviations) = compare(ROUTE, &[exchange], &ROWS, DeviationContext::default());

    Ok(RouteReport {
        route: ROUTE,
        outcome: Outcome::Compared {
            at: At::Aligned(block),
            diffs,
            deviations,
        },
    })
}

fn unaligned(diff: Diff) -> RouteReport {
    RouteReport {
        route: ROUTE,
        outcome: Outcome::Compared {
            at: At::Unaligned,
            diffs: vec![diff],
            deviations: Vec::new(),
        },
    }
}

/// The newest block of `candidates` whose set of `(netuid, total_tao, total_alpha)` equals the
/// squid's body. `None` when no block does, or when a squid row lacks a usable value.
///
/// Takes our rows already read, not the store, so that the read runs alongside the squid's fetch.
fn align_pools(candidates: &[PoolTotals], squid: &[Value]) -> Option<BlockNumber> {
    let theirs = squid
        .iter()
        .map(squid_totals)
        .collect::<Option<BTreeSet<Totals>>>()?;

    let mut by_block: BTreeMap<BlockNumber, BTreeSet<Totals>> = BTreeMap::new();
    for row in candidates {
        by_block.entry(row.block).or_default().insert((
            u64::from(row.netuid.get()),
            u128::from(row.total_tao),
            row.total_alpha,
        ));
    }

    by_block
        .into_iter()
        .rev()
        .find_map(|(block, ours)| (ours == theirs).then_some(block))
}

/// A squid row's totals. Each total is a string or an integer, as tao-data-api's schema allows.
fn squid_totals(row: &Value) -> Option<Totals> {
    let amount = |field: &str| match row.get(field)? {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_u64().map(u128::from),
        _ => None,
    };

    Some((
        row.get("netuid")?.as_u64()?,
        amount("total_tao")?,
        amount("total_alpha")?,
    ))
}

/// Our body of `GET /pools` as it was at `block`. Empty when `block` has no row.
async fn pools_at(store: &Store, block: BlockNumber) -> Result<Vec<PoolDto>, StoreError> {
    Ok(bt_api::pool_dtos(&store.pools_at(block).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::NetUid;
    use serde_json::json;

    fn totals(block: u32, netuid: u16, tao: u64, alpha: u128) -> PoolTotals {
        PoolTotals {
            block: BlockNumber::new(block),
            netuid: NetUid::new(netuid),
            total_tao: tao,
            total_alpha: alpha,
        }
    }

    /// Blocks 12 and 10 hold the same pools, and 11 holds others.
    fn candidates() -> Vec<PoolTotals> {
        vec![
            totals(12, 1, 100, 200),
            totals(12, 2, 7, 8),
            totals(11, 1, 101, 200),
            totals(11, 2, 7, 8),
            totals(10, 1, 100, 200),
            totals(10, 2, 7, 8),
        ]
    }

    fn rows(body: Value) -> Vec<Value> {
        let Value::Array(rows) = body else {
            panic!("an array");
        };
        rows
    }

    #[test]
    fn align_pools_picks_the_newest_matching_block() {
        let squid = rows(json!([
            { "netuid": 2, "total_tao": "7", "total_alpha": "8" },
            { "netuid": 1, "total_tao": "100", "total_alpha": "200" },
        ]));

        assert_eq!(
            align_pools(&candidates(), &squid),
            Some(BlockNumber::new(12))
        );
    }

    #[test]
    fn align_pools_matches_an_integer_total_with_our_string() {
        let squid = rows(json!([
            { "netuid": 1, "total_tao": 101, "total_alpha": "200" },
            { "netuid": 2, "total_tao": "7", "total_alpha": 8 },
        ]));

        assert_eq!(
            align_pools(&candidates(), &squid),
            Some(BlockNumber::new(11))
        );
    }

    #[test]
    fn align_pools_finds_no_block_for_other_totals() {
        let other = rows(json!([
            { "netuid": 1, "total_tao": "100", "total_alpha": "200" },
        ]));
        let unusable = rows(json!([
            { "netuid": 1, "total_tao": "100", "total_alpha": "200" },
            { "netuid": 2, "total_tao": 7.5, "total_alpha": "8" },
        ]));
        let no_netuid = rows(json!([
            { "netuid": 1, "total_tao": "100", "total_alpha": "200" },
            { "total_tao": "7", "total_alpha": "8" },
        ]));

        assert_eq!(align_pools(&candidates(), &other), None);
        assert_eq!(align_pools(&candidates(), &unusable), None);
        assert_eq!(align_pools(&candidates(), &no_netuid), None);
        assert_eq!(align_pools(&[], &[]), None);
    }
}
