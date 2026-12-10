//! `/pools`, compared at the newest of our recent blocks that holds the squid's pools.

use super::client::{Api, Body};
use super::compare::{Diff, Reply};
use super::{At, Exchange, Outcome, Route, RouteReport, Rows, compare_exchanges, poll};
use bt_api::PoolDto;
use bt_domain::BlockNumber;
use bt_store::{PoolTotals, Store, StoreError};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

const ROUTE: &str = Route::Pools.name();

const RECENT_BLOCKS: u32 = 100;

const REREADS: u32 = 3;

pub(super) const ROWS: Rows = Rows {
    key: &["netuid"],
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

type Totals = (u64, u128, u128);

/// Fetches the squid's `/pools`, then compares its body with ours at the newest of our recent
/// blocks that holds the same pools. While no block does, our blocks are read again `poll_every`
/// apart.
pub(super) async fn diff(
    store: &Store,
    squid: &Api,
    poll_every: Duration,
) -> anyhow::Result<RouteReport> {
    let theirs = match squid.rows("pools", Body::Array).await {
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
    let recent = || store.recent_pool_totals(RECENT_BLOCKS);
    let Some(block) = align_pools(poll_every, recent, &theirs).await? else {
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
    let (diffs, deviations) = compare_exchanges(ROUTE, &[exchange], &ROWS);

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

/// The newest block of `read` that holds the pools of `squid`. The squid's block may be one that
/// we commit a moment after it answers, so `read` runs again `every` apart, `REREADS` more times
/// at most, until a block matches.
async fn align_pools<E>(
    every: Duration,
    mut read: impl AsyncFnMut() -> Result<Vec<PoolTotals>, E>,
    squid: &[Value],
) -> Result<Option<BlockNumber>, E> {
    let aligned = async || Ok(matching_block(&read().await?, squid));

    poll::until(every, REREADS, aligned).await
}

fn matching_block(candidates: &[PoolTotals], squid: &[Value]) -> Option<BlockNumber> {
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

async fn pools_at(store: &Store, block: BlockNumber) -> Result<Vec<PoolDto>, StoreError> {
    Ok(bt_api::pool_dtos(&store.pools_at(block).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::NetUid;
    use serde_json::json;
    use std::convert::Infallible;
    use tokio::time::Instant;

    fn totals(block: u32, netuid: u16, tao: u64, alpha: u128) -> PoolTotals {
        PoolTotals {
            block: BlockNumber::new(block),
            netuid: NetUid::new(netuid),
            total_tao: tao,
            total_alpha: alpha,
        }
    }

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
    fn matching_block_is_the_newest_that_holds_the_pools() {
        let squid = rows(json!([
            { "netuid": 2, "total_tao": "7", "total_alpha": "8" },
            { "netuid": 1, "total_tao": "100", "total_alpha": "200" },
        ]));

        assert_eq!(
            matching_block(&candidates(), &squid),
            Some(BlockNumber::new(12))
        );
    }

    #[test]
    fn matching_block_matches_an_integer_total_with_our_string() {
        let squid = rows(json!([
            { "netuid": 1, "total_tao": 101, "total_alpha": "200" },
            { "netuid": 2, "total_tao": "7", "total_alpha": 8 },
        ]));

        assert_eq!(
            matching_block(&candidates(), &squid),
            Some(BlockNumber::new(11))
        );
    }

    #[test]
    fn matching_block_finds_no_block_for_other_totals() {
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

        assert_eq!(matching_block(&candidates(), &other), None);
        assert_eq!(matching_block(&candidates(), &unusable), None);
        assert_eq!(matching_block(&candidates(), &no_netuid), None);
        assert_eq!(matching_block(&[], &[]), None);
    }

    /// The squid's pools at block 13, which `candidates()` lacks.
    fn block_13() -> Vec<Value> {
        rows(json!([
            { "netuid": 1, "total_tao": "102", "total_alpha": "200" },
            { "netuid": 2, "total_tao": "7", "total_alpha": "8" },
        ]))
    }

    /// Reads of `candidates()`, with block 13 above them from the read numbered `from` on,
    /// counted from 1.
    fn committing_block_13(from: u32) -> impl AsyncFnMut() -> Result<Vec<PoolTotals>, Infallible> {
        let mut reads = 0;
        async move || {
            reads += 1;
            let mut blocks = candidates();
            if reads >= from {
                blocks.splice(0..0, [totals(13, 1, 102, 200), totals(13, 2, 7, 8)]);
            }
            Ok(blocks)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn align_pools_reads_again_for_a_block_we_commit_after_the_squid_answers() {
        let began = Instant::now();

        let aligned =
            align_pools(Duration::from_secs(12), committing_block_13(2), &block_13()).await;

        assert_eq!(aligned, Ok(Some(BlockNumber::new(13))));
        assert_eq!(began.elapsed(), Duration::from_secs(12));
    }

    #[tokio::test(start_paused = true)]
    async fn align_pools_finds_no_block_after_three_more_reads() {
        let began = Instant::now();

        let aligned =
            align_pools(Duration::from_secs(12), committing_block_13(5), &block_13()).await;

        assert_eq!(aligned, Ok(None));
        assert_eq!(began.elapsed(), Duration::from_secs(36));
    }
}
