#![allow(clippy::unwrap_used)]
//! The reads of `subnet_price` at a block that is not the tip, against a real database.

mod support;

use bt_domain::{BlockNumber, NetUid};
use bt_store::{PoolRow, PoolTotals, Store};
use chrono::{DateTime, TimeDelta, TimeZone, Utc};

const TIP: u32 = 7_200;

/// The time of block `TIP`.
fn tip() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2025, 11, 12, 16, 0, 0).unwrap()
}

/// The row of subnet 1 that `seeded()` writes with `n`.
fn pool(n: u64) -> PoolRow {
    PoolRow {
        netuid: NetUid::new(1),
        price: n * 10 + 1,
        tao_reserve: n * 10 + 2,
        alpha_reserve: n * 10 + 3,
        alpha_out: n * 10 + 4,
        lifetime_volume: u128::from(n * 10 + 5),
    }
}

/// Subnet 1 at six blocks, each `(block, seconds before the tip, n)`:
///
/// - Blocks 7,198 to 7,200 are 12 seconds apart and end at the tip.
/// - Block 6,600 is two hours old.
/// - Block 1,010 is 24 hours and 6 seconds older than the tip, so it is the day-ago row of the
///   tip, and too new to be the day-ago row of block 7,199.
/// - Block 1,000 is 25 hours older than the tip, so it is the day-ago row of block 7,199.
async fn seeded() -> Store {
    let (store, _) = support::migrated().await;
    let mut tx = store.begin().await.unwrap();
    for (block, secs_before_tip, n) in [
        (7_200, 0, 6),
        (7_199, 12, 5),
        (7_198, 24, 4),
        (6_600, 7_200, 3),
        (1_010, 86_406, 2),
        (1_000, 90_000, 1),
    ] {
        sqlx::query(
            "INSERT INTO subnet_price \
                 (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, \
                  lifetime_volume) \
             VALUES ($1, $2, 1, $3 + 1, $3 + 2, $3 + 3, $3 + 4, $3 + 5)",
        )
        .bind(tip() - TimeDelta::seconds(secs_before_tip))
        .bind(block)
        .bind(i64::from(n) * 10)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();

    store
}

#[tokio::test]
async fn pools_at_the_tip_block_reads_what_pools_at_tip_reads() {
    let store = seeded().await;

    let at_tip = store.pools_at_tip().await.unwrap().unwrap();
    let at_block = store.pools_at(BlockNumber::new(TIP)).await.unwrap();

    assert_eq!(at_tip.tip_block, BlockNumber::new(TIP));
    assert_eq!(at_block, at_tip.rows);
    assert_eq!(at_block, [(pool(6), Some(pool(2)))]);
}

#[tokio::test]
async fn pools_at_an_older_block_takes_the_day_ago_row_of_that_block() {
    let store = seeded().await;

    let at_block = store.pools_at(BlockNumber::new(7_199)).await.unwrap();

    assert_eq!(at_block, [(pool(5), Some(pool(1)))]);
}

#[tokio::test]
async fn pools_at_a_block_with_no_row_or_over_an_hour_old_is_empty() {
    let store = seeded().await;

    assert_eq!(store.pools_at(BlockNumber::new(7_000)).await.unwrap(), []);
    assert_eq!(store.pools_at(BlockNumber::new(6_600)).await.unwrap(), []);
}

#[tokio::test]
async fn recent_pool_totals_reads_the_newest_blocks_down_to_the_depth_and_within_an_hour() {
    let store = seeded().await;
    let totals = |block: u32, n: u64| PoolTotals {
        block: BlockNumber::new(block),
        netuid: NetUid::new(1),
        total_tao: n * 10 + 2,
        total_alpha: u128::from(2 * n * 10 + 7),
    };

    let two_blocks = store.recent_pool_totals(2).await.unwrap();
    let every_block = store.recent_pool_totals(7_000).await.unwrap();

    assert_eq!(two_blocks, [totals(7_200, 6), totals(7_199, 5)]);
    assert_eq!(
        every_block,
        [totals(7_200, 6), totals(7_199, 5), totals(7_198, 4)]
    );
}

#[tokio::test]
async fn recent_pool_totals_of_an_empty_table_is_empty() {
    let (store, _) = support::migrated().await;

    assert_eq!(store.recent_pool_totals(100).await.unwrap(), []);
}
