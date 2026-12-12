#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
//! The expensive data routes through the router, on the rows of `scripts/load-seed.sql`, with
//! the response cache off, so each request reads the database and encodes its body.
//!
//! It needs a PostgreSQL server with TimescaleDB, and it creates the database `bt_bench` in it
//! again on each run:
//!
//! ```sh
//! eval "$(BT_TEST_DB_NAME=bt-bench scripts/test-db.sh)"
//! cargo bench -p bt-api --bench routes --profile perf
//! BT_TEST_DB_NAME=bt-bench scripts/test-db.sh stop
//! ```
//!
//! The `perf` profile builds into `target/perf`, apart from a release build in `target/release`.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use bt_api::{ApiConfig, AppState, router};
use bt_store::{PoolSettings, Store, refresh_stake_yields};
use criterion::{Criterion, criterion_group, criterion_main};
use sqlx::{Connection, Executor, PgConnection};
use tokio::runtime::Runtime;
use tower::ServiceExt;

const SEED: &str = include_str!("../../../scripts/load-seed.sql");

const DATABASE: &str = "bt_bench";

/// A server whose data routes read the seeded rows through a pool of 20, with no cache.
async fn seeded(server: &str) -> Router {
    let mut admin = PgConnection::connect(server).await.unwrap();
    admin
        .execute(format!("DROP DATABASE IF EXISTS {DATABASE} WITH (FORCE)").as_str())
        .await
        .unwrap();
    admin
        .execute(format!("CREATE DATABASE {DATABASE}").as_str())
        .await
        .unwrap();
    let url = format!("{}/{DATABASE}", server.rsplit_once('/').unwrap().0);
    Store::migrate(&url).await.unwrap();

    let mut seeding = PgConnection::connect(&url).await.unwrap();
    sqlx::raw_sql(SEED).execute(&mut seeding).await.unwrap();
    seeding.execute("VACUUM ANALYZE").await.unwrap();
    let ingest = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let mut tx = ingest.begin().await.unwrap();
    refresh_stake_yields(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    seeding.execute("ANALYZE stake_yield").await.unwrap();

    let config = ApiConfig {
        response_cache_bytes: 0,
        ..ApiConfig::default()
    };
    let db = Store::connect(&url, config.pool(config.db_max_connections))
        .await
        .unwrap();
    let ops = Store::connect(&url, config.pool(2)).await.unwrap();
    router(AppState::new(db, ops, config))
}

/// The body of a `GET` of `path`, after asserting a 200.
async fn get(app: Router, path: &str) -> Vec<u8> {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    body.to_vec()
}

fn routes(c: &mut Criterion) {
    let Ok(server) = std::env::var("BT_TEST_DATABASE_URL") else {
        eprintln!("BT_TEST_DATABASE_URL is not set. Start a server with scripts/test-db.sh");
        return;
    };
    let runtime = Runtime::new().unwrap();
    let app = runtime.block_on(seeded(&server));
    let first: serde_json::Value =
        serde_json::from_slice(&runtime.block_on(get(app.clone(), "/v1/validators?limit=1")))
            .unwrap();
    let rank_1 = first["data"][0]["hotkey"].as_str().unwrap().to_owned();

    let mut group = c.benchmark_group("routes");
    for (name, path) in [
        (
            "subnet_stakes_largest_1000_rows",
            "/v1/subnets/1/stakes?limit=1000".to_owned(),
        ),
        (
            "subnet_stakes_largest_100_rows",
            "/v1/subnets/1/stakes".to_owned(),
        ),
        (
            "subnet_stakes_root_193_rows",
            "/v1/subnets/0/stakes?limit=1000".to_owned(),
        ),
        (
            "validator_stakes_129_rows",
            format!("/v1/validators/{rank_1}/stakes"),
        ),
        (
            "validators_1000_rows",
            "/v1/validators?limit=1000".to_owned(),
        ),
        ("subnets_128_rows", "/v1/subnets?limit=1000".to_owned()),
    ] {
        let body = runtime.block_on(get(app.clone(), &path));
        let rows: serde_json::Value = serde_json::from_slice(&body).unwrap();
        eprintln!(
            "{name}: {path} answers {} rows in {} bytes",
            rows["data"].as_array().unwrap().len(),
            body.len()
        );
        group.bench_function(name, |b| {
            b.iter(|| runtime.block_on(get(app.clone(), &path)));
        });
    }
    group.finish();
}

criterion_group!(benches, routes);
criterion_main!(benches);
