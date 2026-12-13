#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Builds the `GET /v1/subnets` body for 128 subnets, with no database and no HTTP.

use bt_api::subnet_dtos;
use bt_domain::{Alpha, BlockNumber, NetUid, Rao, RaoSum};
use bt_store::{PoolRow, SubnetRow};
use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;

const SUBNETS: u16 = 128;

fn row(netuid: u16, block: u32, drift: u64) -> PoolRow {
    let n = u64::from(netuid);
    PoolRow {
        netuid: NetUid::new(netuid),
        block: BlockNumber::new(block),
        price: Rao::new(3_000_000 + n * 917_331 + drift),
        tao_reserve: Rao::new(40_000_000_000_000 + n * 1_234_567_891 + drift),
        alpha_reserve: Alpha::new(1_500_000_000_000_000 + n * 9_876_543_211),
        alpha_out: Alpha::new(2_100_000_000_000_000 + n * 7_654_321_099),
        lifetime_volume: RaoSum::new(
            900_000_000_000_000_000 + u128::from(n) * 31_415_926_535 + u128::from(drift),
        ),
    }
}

fn subnets_body(c: &mut Criterion) {
    let rows: Vec<SubnetRow> = (1..=SUBNETS)
        .map(|netuid| SubnetRow {
            pool: row(netuid, 9_007_200, 51_234),
            day_ago: Some(row(netuid, 9_000_000, 0)),
            identity: None,
        })
        .collect();
    let body = serde_json::to_vec(&subnet_dtos(&rows)).unwrap();
    let parsed: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed.len(), usize::from(SUBNETS));

    c.bench_function("subnets_body_128_subnets", |b| {
        b.iter(|| serde_json::to_vec(&subnet_dtos(black_box(&rows))).unwrap());
    });
}

criterion_group!(benches, subnets_body);
criterion_main!(benches);
