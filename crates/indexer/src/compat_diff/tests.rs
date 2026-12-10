//! `compat diff` end to end: a real database, our real API, and a stand-in squid with canned
//! bodies, each served on a port of its own.

mod stake;

use super::compare::Reply;
use super::*;
use axum::Router;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use bt_api::{ApiConfig, AppState};
use chrono::{DateTime, TimeDelta, TimeZone};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The time of block 12, the tip.
fn tip() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2025, 11, 12, 16, 0, 0).unwrap()
}

/// `(block, netuid, tao_reserve, alpha_reserve, alpha_out)` at a price of 1 TAO. Subnet 1's
/// TAO reserve tells the three blocks apart.
const ROWS: &[(i32, i32, i64, i64, i64)] = &[
    (10, 1, 100, 150, 50),
    (10, 2, 7, 5, 3),
    (11, 1, 101, 150, 50),
    (11, 2, 7, 5, 3),
    (12, 1, 102, 150, 50),
    (12, 2, 7, 5, 3),
];

/// Our body of `/pools` at block 11.
const BLOCK_11: &str = concat!(
    r#"[{"netuid":1,"total_tao":"101","total_alpha":"200","price":"1","price_change_1_day":"0","market_cap":"200","tao_volume_24_hr":"0"},"#,
    r#"{"netuid":2,"total_tao":"7","total_alpha":"8","price":"1","price_change_1_day":"0","market_cap":"8","tao_volume_24_hr":"0"}]"#,
);

/// The SS58 prefix-42 addresses of the keys of 32 equal bytes, as in the API's tests.
const KEY_2: &str = "5C7LYpP2ZH3tpKbvVvwiVe54AapxErdPBbvkYhe6y9ZBkqWt";
const KEY_3: &str = "5C8etthaGJi5SkQeEDSaK32ABBjkhwDeK9ksQCTLEGM3EH14";
const KEY_4: &str = "5C9yEy27yLNG5BDMxVwS8RyGBneZB1ouShazFhGZVP8thK5z";

/// The snapshot every test's jobs sit at, unless it says otherwise.
const SNAPSHOT: u32 = 9_491_300;

/// The seed of every test's hotkey sample.
const SEED: u64 = 7;

/// A run that never waits for a window, nor between two reads.
fn now() -> Run {
    Run {
        deadline: Instant::now(),
        seed: SEED,
        poll_every: Duration::ZERO,
    }
}

async fn seeded() -> Store {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    for &(block, netuid, tao, alpha, out) in ROWS {
        sqlx::query(
            "INSERT INTO subnet_price \
                 (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, \
                  lifetime_volume) \
             VALUES ($1, $2, $3, 1000000000, $4, $5, $6, 0)",
        )
        .bind(tip() - TimeDelta::seconds(i64::from(12 - block) * 12))
        .bind(block)
        .bind(netuid)
        .bind(tao)
        .bind(alpha)
        .bind(out)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    for statement in [
        "INSERT INTO validator \
             (hotkey, name, take, global_weighted_stake, global_nominators, active_subnets, \
              snapshot_block) \
         VALUES (decode(repeat('04', 32), 'hex'), 'Top', 0, 9000, 3, 2, 9491300), \
                (decode(repeat('02', 32), 'hex'), 'Two', 0, 5000, 1, 1, 9491300), \
                (decode(repeat('03', 32), 'hex'), NULL, 0, 5000, 0, 0, 9491300)",
        "INSERT INTO subnet_identity \
             (netuid, name, description, url, github_repo, discord, contact, logo_url, \
              additional, updated_block) \
         VALUES (1, 'Apex', NULL, NULL, NULL, NULL, NULL, NULL, NULL, 8900), \
                (64, 'Chutes', 'Serverless compute', 'https://chutes.ai', NULL, NULL, NULL, \
                 NULL, NULL, 9000)",
    ] {
        sqlx::query(statement).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();

    store
}

/// Puts the `validators` and `identities` checkpoints and the head at the given blocks.
async fn at(store: &Store, validators: u32, identities: u32, head: u32) {
    let block = |n: u32| i32::try_from(n).unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO chain_head (id, finalized_block, finalized_ts) VALUES (1, $1, now()) \
         ON CONFLICT (id) DO UPDATE SET finalized_block = EXCLUDED.finalized_block",
    )
    .bind(block(head))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checkpoint \
             (worker, mode, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
         VALUES ('validators', 'live', 9491000, $1, now(), $1, 1), \
                ('identities', 'live', 9491000, $2, now(), $2, 1) \
         ON CONFLICT (worker) DO UPDATE SET last_block = EXCLUDED.last_block",
    )
    .bind(block(validators))
    .bind(block(identities))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

fn validators_body(order: [(&str, Option<&str>, &str, u32, u32); 3]) -> String {
    let rows: Vec<Value> = (1..)
        .zip(order)
        .map(|(rank, (hotkey, name, stake, nominators, active))| {
            json!({
                "hotkey": hotkey,
                "name": name,
                "global_weighted_stake": stake,
                "global_nominators": nominators,
                "active_subnets": active,
                "rank": rank,
            })
        })
        .collect();

    Value::from(rows).to_string()
}

const TOP: (&str, Option<&str>, &str, u32, u32) = (KEY_4, Some("Top"), "9000", 3, 2);
const TWO: (&str, Option<&str>, &str, u32, u32) = (KEY_2, Some("Two"), "5000", 1, 1);
const THREE: (&str, Option<&str>, &str, u32, u32) = (KEY_3, None, "5000", 0, 0);

/// The squid's body of `/v1/subnet-identities` with subnet 1 named `apex`. Its
/// `updatedAtBlock` differs from ours, and tao-data-api drops the key.
fn identities_body(apex: &str) -> String {
    json!({ "subnets": [
        {
            "netuid": 1, "name": apex, "description": null, "url": null, "githubRepo": null,
            "discord": null, "contact": null, "logoUrl": null, "additional": null,
            "updatedAtBlock": 1,
        },
        {
            "netuid": 64, "name": "Chutes", "description": "Serverless compute",
            "url": "https://chutes.ai", "githubRepo": null, "discord": null, "contact": null,
            "logoUrl": null, "additional": null, "updatedAtBlock": 1,
        },
    ]})
    .to_string()
}

async fn listen(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    addr
}

/// The API at `addr`, which sends a failed request again at once.
fn api(addr: SocketAddr) -> Api {
    Api::new(
        Url::parse(&format!("http://{addr}/")).unwrap(),
        Duration::ZERO,
    )
    .unwrap()
}

async fn serve(app: Router) -> Api {
    api(listen(app).await)
}

/// A stand-in squid that answers each `(path, status, body)`, and any other path with a 404.
async fn squid(routes: Vec<(impl AsRef<str>, StatusCode, String)>) -> Api {
    let mut app = Router::new();
    for (path, status, body) in routes {
        app = app.route(
            path.as_ref(),
            axum::routing::get(move || async move {
                (status, [(CONTENT_TYPE, "application/json")], body)
            }),
        );
    }

    serve(app).await
}

/// Our API over `store`, as `serve` runs it.
async fn ours(store: &Store) -> Api {
    let state = AppState::new(store.clone(), store.clone(), ApiConfig::default(), None);

    serve(bt_api::router(state)).await
}

/// A squid that answers both snapshot routes.
async fn snapshot_squid(validators: String, identities: String) -> Api {
    squid(vec![
        ("/validators", StatusCode::OK, validators),
        ("/v1/subnet-identities", StatusCode::OK, identities),
    ])
    .await
}

async fn diff_snapshots(store: &Store, squid: Api) -> Vec<RouteReport> {
    let sides = Sides {
        ours: ours(store).await,
        squid,
    };

    diff(
        store,
        &sides,
        &[Route::Validators, Route::SubnetIdentities],
        now(),
    )
    .await
    .unwrap()
}

async fn diff_pools(store: &Store, squid: &Api) -> RouteReport {
    pools::diff(store, squid, Duration::ZERO).await.unwrap()
}

#[tokio::test]
async fn aligns_at_the_older_block_the_squid_serves() {
    let store = seeded().await;
    let squid = squid(vec![("/pools", StatusCode::OK, BLOCK_11.to_owned())]).await;

    let report = diff_pools(&store, &squid).await;

    assert_eq!(
        render_text(&[report]),
        "pools: aligned at block 11, 0 differences, 0 documented deviations\n\
         total: 0 differences, 0 documented deviations\n"
    );
}

#[tokio::test]
async fn reports_the_one_field_that_differs() {
    let store = seeded().await;
    let body = BLOCK_11.replace(r#""market_cap":"8""#, r#""market_cap":8"#);
    let squid = squid(vec![("/pools", StatusCode::OK, body)]).await;

    let report = diff_pools(&store, &squid).await;

    assert_eq!(
        report.diffs(),
        [Diff::Field {
            route: "pools",
            key: "netuid=2".to_owned(),
            field: "market_cap",
            ours: Value::from("8"),
            theirs: Value::from(8),
        }]
    );
    assert_eq!(
        render_text(&[report]),
        "pools: aligned at block 11, 1 difference, 0 documented deviations\n  \
         netuid=2 market_cap: ours \"8\", theirs 8\n\
         total: 1 difference, 0 documented deviations\n"
    );
}

#[tokio::test]
async fn pools_in_another_order_differ() {
    let store = seeded().await;
    let rows: Vec<Value> = serde_json::from_str(BLOCK_11).unwrap();
    let body = Value::from(rows.into_iter().rev().collect::<Vec<_>>()).to_string();
    let squid = squid(vec![("/pools", StatusCode::OK, body)]).await;

    let report = diff_pools(&store, &squid).await;

    assert_eq!(
        render_text(&[report]),
        "pools: aligned at block 11, 2 differences, 0 documented deviations\n  \
         netuid=1 order: ours at 1, theirs at 2\n  \
         netuid=2 order: ours at 2, theirs at 1\n\
         total: 2 differences, 0 documented deviations\n"
    );
}

#[tokio::test]
async fn totals_no_block_holds_are_unaligned() {
    let store = seeded().await;
    let body = BLOCK_11.replace(r#""total_tao":"101""#, r#""total_tao":"999""#);
    let squid = squid(vec![("/pools", StatusCode::OK, body)]).await;

    let report = diff_pools(&store, &squid).await;

    assert_eq!(
        render_text(&[report]),
        "pools: no aligned block, 1 difference, 0 documented deviations\n  \
         no block of our last 100 holds the squid's pools\n\
         total: 1 difference, 0 documented deviations\n"
    );
}

#[tokio::test]
async fn a_squid_error_is_a_status_difference() {
    let store = seeded().await;
    let squid = squid(vec![(
        "/pools",
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}".to_owned(),
    )])
    .await;

    let report = diff_pools(&store, &squid).await;

    assert_eq!(
        report.diffs(),
        [Diff::Status {
            route: "pools",
            key: String::new(),
            ours: Reply::Rows,
            theirs: Reply::Http(500),
        }]
    );
}

/// A stand-in squid whose `/pools` answers its first `failures` requests with a 502 and the
/// others with `BLOCK_11`, at the address returned with the count of its requests.
async fn failing_squid(failures: usize) -> (SocketAddr, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let pools = move || {
        let earlier = counted.fetch_add(1, Ordering::SeqCst);
        async move {
            if earlier < failures {
                (StatusCode::BAD_GATEWAY, String::new())
            } else {
                (StatusCode::OK, BLOCK_11.to_owned())
            }
        }
    };

    let addr = listen(Router::new().route("/pools", axum::routing::get(pools))).await;
    (addr, requests)
}

#[tokio::test]
async fn a_request_that_fails_once_is_sent_again_after_the_wait() {
    let store = seeded().await;
    let (addr, requests) = failing_squid(1).await;
    let wait = Duration::from_millis(50);
    let squid = Api::new(Url::parse(&format!("http://{addr}/")).unwrap(), wait).unwrap();
    let began = Instant::now();

    let report = diff_pools(&store, &squid).await;

    assert_eq!(
        render_text(&[report]),
        "pools: aligned at block 11, 0 differences, 0 documented deviations\n\
         total: 0 differences, 0 documented deviations\n"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert!(began.elapsed() >= wait, "{:?}", began.elapsed());
}

#[tokio::test]
async fn a_request_that_fails_twice_is_a_status_difference() {
    let store = seeded().await;
    let (addr, requests) = failing_squid(usize::MAX).await;

    let report = diff_pools(&store, &api(addr)).await;

    assert_eq!(
        report.diffs(),
        [Diff::Status {
            route: "pools",
            key: String::new(),
            ours: Reply::Rows,
            theirs: Reply::Http(502),
        }]
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_body_that_is_not_an_array_is_a_status_difference() {
    let store = seeded().await;
    let squid = squid(vec![(
        "/pools",
        StatusCode::OK,
        r#"{"pools":[]}"#.to_owned(),
    )])
    .await;

    let report = diff_pools(&store, &squid).await;

    assert_eq!(
        report.diffs(),
        [Diff::Status {
            route: "pools",
            key: String::new(),
            ours: Reply::Rows,
            theirs: Reply::Failed("the body is not an array".to_owned()),
        }]
    );
}

#[tokio::test]
async fn a_body_that_is_not_json_is_a_status_difference() {
    let store = seeded().await;
    let squid = squid(vec![("/pools", StatusCode::OK, "<html>".to_owned())]).await;

    let report = diff_pools(&store, &squid).await;

    assert_eq!(
        report.diffs(),
        [Diff::Status {
            route: "pools",
            key: String::new(),
            ours: Reply::Rows,
            theirs: Reply::Failed("the body is not JSON".to_owned()),
        }]
    );
}

#[tokio::test]
async fn snapshot_routes_are_clean_inside_the_window() {
    let store = seeded().await;
    at(&store, SNAPSHOT, SNAPSHOT, SNAPSHOT + 45).await;
    let squid = snapshot_squid(validators_body([TOP, TWO, THREE]), identities_body("Apex")).await;

    let reports = diff_snapshots(&store, squid).await;

    assert_eq!(
        render_text(&reports),
        "validators: snapshot 9491300, 0 differences, 0 documented deviations\n\
         subnet_identities: snapshot 9491300, 0 differences, 0 documented deviations\n\
         total: 0 differences, 0 documented deviations\n"
    );
}

#[tokio::test]
async fn validators_tied_in_the_other_order_are_documented_deviations() {
    let store = seeded().await;
    at(&store, SNAPSHOT, SNAPSHOT, SNAPSHOT + 45).await;
    let squid = snapshot_squid(validators_body([TOP, THREE, TWO]), identities_body("Apex")).await;

    let reports = diff_snapshots(&store, squid).await;

    assert_eq!(
        render_text(&reports),
        format!(
            "validators: snapshot 9491300, 0 differences, 2 documented deviations\n  \
             hotkey={KEY_3}: order within a tie, documented (D28)\n  \
             hotkey={KEY_2}: order within a tie, documented (D28)\n\
             subnet_identities: snapshot 9491300, 0 differences, 0 documented deviations\n\
             total: 0 differences, 2 documented deviations\n"
        )
    );
}

#[tokio::test]
async fn a_changed_name_is_one_field_difference() {
    let store = seeded().await;
    at(&store, SNAPSHOT, SNAPSHOT, SNAPSHOT + 45).await;
    let squid = snapshot_squid(
        validators_body([TOP, TWO, THREE]),
        identities_body("Apex v2"),
    )
    .await;

    let reports = diff_snapshots(&store, squid).await;

    assert_eq!(
        reports
            .iter()
            .flat_map(RouteReport::diffs)
            .collect::<Vec<_>>(),
        [&Diff::Field {
            route: "subnet_identities",
            key: "netuid=1".to_owned(),
            field: "name",
            ours: json!("Apex"),
            theirs: json!("Apex v2"),
        }]
    );
}

#[tokio::test]
async fn a_closed_window_without_a_wait_skips_the_snapshot_routes() {
    let store = seeded().await;
    at(&store, SNAPSHOT, SNAPSHOT, SNAPSHOT + 10).await;
    let squid = snapshot_squid(validators_body([TOP, TWO, THREE]), "[]".to_owned()).await;

    let reports = diff_snapshots(&store, squid).await;

    assert_eq!(
        render_text(&reports),
        "validators: skipped, no snapshot window, checkpoint at block 9491300, head at block 9491310\n\
         subnet_identities: skipped, no snapshot window, checkpoint at block 9491300, head at block 9491310\n\
         total: 0 differences, 0 documented deviations, 2 routes skipped\n"
    );
}

#[tokio::test]
async fn a_snapshot_that_moves_during_the_fetch_is_skipped() {
    let store = seeded().await;
    at(&store, SNAPSHOT, SNAPSHOT, SNAPSHOT + 45).await;
    let moved = store.clone();
    let app = Router::new().route(
        "/validators",
        axum::routing::get(move || {
            let moved = moved.clone();
            async move {
                at(&moved, SNAPSHOT + 100, SNAPSHOT + 100, SNAPSHOT + 101).await;
                "[]"
            }
        }),
    );
    let sides = Sides {
        ours: ours(&store).await,
        squid: serve(app).await,
    };

    let reports = diff(&store, &sides, &[Route::Validators], now())
        .await
        .unwrap();

    assert_eq!(
        render_text(&reports),
        "validators: skipped, snapshot 9491300 moved to block 9491400 during the fetch, head at \
         block 9491401\n\
         total: 0 differences, 0 documented deviations, 1 route skipped\n"
    );
}

#[tokio::test]
async fn renders_a_run_with_a_deviation_and_a_skip_as_one_json_line() {
    let store = seeded().await;
    at(&store, SNAPSHOT, SNAPSHOT - 100, SNAPSHOT + 45).await;
    let squid = snapshot_squid(validators_body([TOP, THREE, TWO]), identities_body("Apex")).await;

    let reports = diff_snapshots(&store, squid).await;

    assert_eq!(
        render_json(tip(), SEED, &Ok(reports)),
        concat!(
            r#"{"at":"2025-11-12T16:00:00Z","seed":7,"routes":["#,
            r#"{"route":"validators","block":9491300,"differences":0,"deviations":2,"skipped":null},"#,
            r#"{"route":"subnet_identities","block":null,"differences":0,"deviations":0,"skipped":"no snapshot window, checkpoint at block 9491200, head at block 9491345"}],"#,
            r#""differences":0,"diffs":[],"deviations":2,"documented":["#,
            r#"{"kind":"tie_order","route":"validators","key":"hotkey=5C8etthaGJi5SkQeEDSaK32ABBjkhwDeK9ksQCTLEGM3EH14"},"#,
            r#"{"kind":"tie_order","route":"validators","key":"hotkey=5C7LYpP2ZH3tpKbvVvwiVe54AapxErdPBbvkYhe6y9ZBkqWt"}],"#,
            r#""skipped":1}"#,
        )
    );
}

/// An address that refuses every connection.
fn closed() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

/// How each side answered every request of `reports` that a side failed, and whether our
/// `/validators` gave no hotkeys.
fn replies(reports: &[RouteReport]) -> (Vec<(&Reply, &Reply)>, bool) {
    let diffs = || reports.iter().flat_map(RouteReport::diffs);
    let statuses = diffs().filter_map(|diff| match diff {
        Diff::Status { ours, theirs, .. } => Some((ours, theirs)),
        _ => None,
    });
    let unsampled = diffs().any(|diff| matches!(diff, Diff::NoSample { .. }));

    (statuses.collect(), unsampled)
}

#[track_caller]
fn assert_names_no_address(reports: anyhow::Result<Vec<RouteReport>>, ports: &[u16]) {
    let text = render_text(reports.as_deref().unwrap());
    let json = render_json(tip(), SEED, &reports);

    for output in [&text, &json] {
        assert!(!output.contains("127.0.0.1"), "{output}");
        for port in ports {
            assert!(!output.contains(&port.to_string()), "{output}");
        }
    }
}

#[tokio::test]
async fn no_output_names_either_url() {
    let store = seeded().await;
    at(&store, SNAPSHOT, SNAPSHOT, SNAPSHOT + 45).await;
    let (ours, theirs) = (closed(), closed());
    let sides = Sides {
        ours: api(ours),
        squid: api(theirs),
    };

    let reports = diff(&store, &sides, Route::value_variants(), now()).await;

    let (statuses, unsampled) = replies(reports.as_deref().unwrap());
    // `/pools`, the two snapshot routes, and the subnets 0, 1, and 2.
    assert!(
        matches!(
            statuses.as_slice(),
            [
                (Reply::Rows, Reply::Failed(_)),
                (Reply::Failed(_), Reply::Failed(_)),
                (Reply::Failed(_), Reply::Failed(_)),
                (Reply::Failed(_), Reply::Failed(_)),
                (Reply::Failed(_), Reply::Failed(_)),
                (Reply::Failed(_), Reply::Failed(_)),
            ]
        ),
        "{statuses:?}"
    );
    assert!(unsampled);
    assert_names_no_address(reports, &[ours.port(), theirs.port()]);
}

/// Our API must answer `/validators` before a hotkey is asked for, so this run fails only the
/// squid: `/pools`, the two snapshot routes, the subnets 0, 1, and 2, and the three hotkeys.
#[tokio::test]
async fn no_output_names_the_squid_url_on_any_request_path() {
    let store = seeded().await;
    at(&store, SNAPSHOT, SNAPSHOT, SNAPSHOT + 45).await;
    let theirs = closed();
    let sides = Sides {
        ours: ours(&store).await,
        squid: api(theirs),
    };

    let reports = diff(&store, &sides, Route::value_variants(), now()).await;

    let (statuses, unsampled) = replies(reports.as_deref().unwrap());
    let refused = Reply::Failed("could not connect, connection refused".to_owned());
    assert_eq!(statuses, [(&Reply::Rows, &refused); 9]);
    assert!(!unsampled);
    assert_names_no_address(reports, &[theirs.port()]);
}

/// The stand-in speaks plain HTTP, so the TLS handshake fails inside rustls, whose errors are
/// free text.
#[tokio::test]
async fn a_tls_failure_is_told_apart_from_a_closed_port_and_names_no_host() {
    let store = seeded().await;
    let port = listen(Router::new()).await.port();
    let url = Url::parse(&format!("https://localhost:{port}/")).unwrap();
    let squid = Api::new(url, Duration::ZERO).unwrap();

    let report = diff_pools(&store, &squid).await;

    assert_eq!(
        report.diffs(),
        [Diff::Status {
            route: "pools",
            key: String::new(),
            ours: Reply::Rows,
            theirs: Reply::Failed("could not connect, other error".to_owned()),
        }]
    );
}

#[test]
fn local_url_reaches_an_unspecified_address_through_the_loopback() {
    let url = |addr: &str| local_url(addr.parse().unwrap()).unwrap().to_string();

    assert_eq!(url("0.0.0.0:8080"), "http://127.0.0.1:8080/");
    assert_eq!(url("[::]:8080"), "http://[::1]:8080/");
    assert_eq!(url("10.0.0.5:18080"), "http://10.0.0.5:18080/");
}

/// The keys of each row schema in `tests/compat/tda-schemas.mjs`, by the name it is exported
/// under. Zod strips every other key, so a client of tao-data-api never sees one.
fn tda_schema_keys() -> BTreeMap<String, BTreeSet<String>> {
    const PRINT_KEYS: &str = r#"
        const schemas = await import("./tests/compat/tda-schemas.mjs");
        const keys = (schema) => Object.keys(schema.shape);
        console.log(JSON.stringify({
            pool: keys(schemas.pool),
            validator: keys(schemas.validator),
            subnetValidator: keys(schemas.subnetValidator),
            validatorSubnet: keys(schemas.validatorSubnet),
            subnetIdentities: keys(schemas.subnetIdentities.shape.subnets.element),
        }));
    "#;
    let output = std::process::Command::new("node")
        .args(["--input-type=module", "--eval", PRINT_KEYS])
        .current_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .output()
        .expect("the schema test runs `node`, which must be on the PATH");
    assert!(
        output.status.success(),
        "Run `npm ci --prefix tests/compat` if zod is missing.\n{}",
        String::from_utf8_lossy(&output.stderr),
    );

    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn every_route_compares_exactly_the_keys_tao_data_api_keeps() {
    let kept = |rows: &Rows| -> BTreeSet<String> {
        rows.keep.iter().map(|key| (*key).to_owned()).collect()
    };

    let compared = BTreeMap::from([
        ("pool".to_owned(), kept(&pools::ROWS)),
        ("validator".to_owned(), kept(&validators::ROUTE.rows)),
        (
            "subnetValidator".to_owned(),
            kept(&StakeRoute::SubnetValidators.rows()),
        ),
        (
            "validatorSubnet".to_owned(),
            kept(&StakeRoute::ValidatorSubnets.rows()),
        ),
        ("subnetIdentities".to_owned(), kept(&identities::ROUTE.rows)),
    ]);

    assert_eq!(compared, tda_schema_keys());
}

#[test]
fn a_route_is_named_in_a_report_as_its_value_for_the_route_flag() {
    let flag_values: Vec<String> = Route::value_variants()
        .iter()
        .map(|route| route.to_possible_value().unwrap().get_name().to_owned())
        .collect();
    let names: Vec<&str> = Route::value_variants()
        .iter()
        .map(|route| route.name())
        .collect();

    assert_eq!(flag_values, names);
    assert_eq!(
        names,
        [
            "pools",
            "validators",
            "subnet_identities",
            "subnet_validators",
            "validator_subnets"
        ]
    );
}
