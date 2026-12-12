#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Builds the `GET /pools` body for 128 subnets, with no database and no HTTP.

use bt_api::pool_dtos;
use bt_domain::{BlockNumber, NetUid};
use bt_store::PoolRow;
use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;

const SUBNETS: u16 = 128;

fn row(netuid: u16, block: u32, drift: u64) -> PoolRow {
    let n = u64::from(netuid);
    PoolRow {
        netuid: NetUid::new(netuid),
        block: BlockNumber::new(block),
        price: 3_000_000 + n * 917_331 + drift,
        tao_reserve: 40_000_000_000_000 + n * 1_234_567_891 + drift,
        alpha_reserve: 1_500_000_000_000_000 + n * 9_876_543_211,
        alpha_out: 2_100_000_000_000_000 + n * 7_654_321_099,
        lifetime_volume: 900_000_000_000_000_000
            + u128::from(n) * 31_415_926_535
            + u128::from(drift),
    }
}

fn pools_body(c: &mut Criterion) {
    let rows: Vec<(PoolRow, Option<PoolRow>)> = (1..=SUBNETS)
        .map(|netuid| {
            (
                row(netuid, 9_007_200, 51_234),
                Some(row(netuid, 9_000_000, 0)),
            )
        })
        .collect();
    let body = serde_json::to_vec(&pool_dtos(&rows)).unwrap();
    let parsed: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed.len(), usize::from(SUBNETS));

    c.bench_function("pools_body_128_subnets", |b| {
        b.iter(|| serde_json::to_vec(&pool_dtos(black_box(&rows))).unwrap());
    });
}

criterion_group!(benches, pools_body);
criterion_main!(benches);
