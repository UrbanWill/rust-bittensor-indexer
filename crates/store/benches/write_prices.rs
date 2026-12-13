#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Writes a 500-block batch of `subnet_price` rows to a test database, as the writer commits it.

use bt_test_support::db as support;

use bt_domain::{
    Alpha, BlockHash, BlockNumber, BlockRef, BlockState, NetUid, PricePoint, PriceSource, Prices,
    Rao, RaoSum, SpecAt, SpecVersion, Timestamp,
};
use bt_store::insert_prices;
use chrono::{TimeZone, Utc};
use criterion::{Criterion, SamplingMode, Throughput, criterion_group, criterion_main};
use std::time::{Duration, Instant};

const BLOCKS: u32 = 500;
const SUBNETS: u16 = 128;
#[expect(
    clippy::as_conversions,
    reason = "a u32 and a u16 widen to an i64 exactly, and `From` is not const"
)]
const ROWS: i64 = BLOCKS as i64 * SUBNETS as i64;
const FIRST_BLOCK: u32 = 9_490_000;
const FIRST_TS: i64 = 1_796_000_000;

fn batch() -> Vec<Prices> {
    (0..BLOCKS)
        .map(|i| {
            let ts = Utc.timestamp_opt(FIRST_TS + 12 * i64::from(i), 0).unwrap();
            let points = (1..=SUBNETS)
                .map(|netuid| {
                    let n = u64::from(netuid) * 1_000 + u64::from(i);
                    PricePoint {
                        netuid: NetUid::new(netuid),
                        price: Rao::new(3_000_000 + n),
                        tao_reserve: Rao::new(40_000_000_000_000 + n),
                        alpha_reserve: Alpha::new(1_500_000_000_000_000 + n),
                        alpha_out: Alpha::new(2_100_000_000_000_000 + n),
                        lifetime_volume: RaoSum::new(900_000_000_000_000_000 + u128::from(n)),
                    }
                })
                .collect();
            Prices {
                state: BlockState {
                    at: BlockRef {
                        number: BlockNumber::new(FIRST_BLOCK + i),
                        hash: BlockHash([7; 32]),
                        spec: SpecAt {
                            executed_by: SpecVersion::new(490),
                            state: SpecVersion::new(490),
                        },
                    },
                    ts: Timestamp(ts),
                },
                source: PriceSource::AllSubnetsApi,
                points,
            }
        })
        .collect()
}

fn write_batch(c: &mut Criterion) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (store, url) = runtime.block_on(support::migrated());
    let admin = runtime.block_on(sqlx::PgPool::connect(&url)).unwrap();
    let batch = batch();
    let mut rows_written: i64 = 0;

    let mut group = c.benchmark_group("store");
    group.sampling_mode(SamplingMode::Flat);
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(20));
    group.throughput(Throughput::Elements(u64::try_from(ROWS).unwrap()));
    group.bench_function("subnet_price_500_blocks", |b| {
        b.iter_custom(|iters| {
            let mut timed = Duration::ZERO;
            for _ in 0..iters {
                runtime.block_on(async {
                    // Every iteration inserts all of its rows, none of them taking the
                    // `ON CONFLICT DO NOTHING` path.
                    sqlx::query("TRUNCATE subnet_price")
                        .execute(&admin)
                        .await
                        .unwrap();
                    let started = Instant::now();
                    let mut tx = store.begin().await.unwrap();
                    insert_prices(&mut tx, &batch).await.unwrap();
                    tx.commit().await.unwrap();
                    timed += started.elapsed();
                    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM subnet_price")
                        .fetch_one(&admin)
                        .await
                        .unwrap();
                    assert_eq!(stored, ROWS);
                });
                rows_written += ROWS;
            }
            timed
        });
    });
    group.finish();

    runtime.block_on(admin.close());
    eprintln!("subnet_price rows written: {rows_written}");
}

criterion_group!(benches, write_batch);
criterion_main!(benches);
