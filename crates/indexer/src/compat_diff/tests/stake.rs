//! The two stake routes end to end, on stakes of the three validators of `seeded()`.

use super::*;
use crate::compat_diff::compare::apy_matches;
use bt_domain::Hotkey;
use std::collections::BTreeMap;

/// `1.001^8766 − 1`: 12 hourly epochs of 0.1% on a subnet 12 hours old.
const EARNER_APY: f64 = 6_383.445_495_408_301;

/// The chain time both APY jobs have committed: the clock, to the second. Our 30-day windows
/// then start where the squid's do, within the slack between two clocks.
fn anchor() -> DateTime<Utc> {
    DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap()
}

/// A validator at a take of 100%, which `seeded()` does not have.
fn full_take() -> Hotkey {
    Hotkey::new([5; 32])
}

async fn stake(store: &Store, hotkey: &str, netuid: i32, alpha_stake: i64) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, snapshot_block) \
         VALUES ($1, $2, $3, 9491300)",
    )
    .bind(Hotkey::from_ss58(hotkey).unwrap().bytes().as_slice())
    .bind(netuid)
    .bind(alpha_stake)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

/// One epoch of 0.1% at `ts`, in a block the `epochs` job of `staked()` has committed.
async fn epoch(store: &Store, hotkey: &str, netuid: i32, ts: DateTime<Utc>) {
    epoch_in_block(store, 99_000, hotkey, netuid, ts).await;
}

/// One epoch of 0.1% at `ts`, in `block`.
async fn epoch_in_block(store: &Store, block: i32, hotkey: &str, netuid: i32, ts: DateTime<Utc>) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         VALUES ($1, $4, $2, $3, 1, 1000)",
    )
    .bind(ts)
    .bind(netuid)
    .bind(Hotkey::from_ss58(hotkey).unwrap().bytes().as_slice())
    .bind(block)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

/// `seeded()` inside the `validators` window, with both APY jobs at block 100,000 and `anchor`,
/// and these stakes:
///
/// - `KEY_4` has 1,000 on subnet 1, where its 12 hourly epochs make it the earner of
///   `EARNER_APY`, and 700 on root, with no basket snapshot.
/// - `KEY_2` has 500 on subnet 1 and no epoch, so it earned 0 on a measurable subnet.
/// - `KEY_3` has 300 on subnet 2, which has no epoch, so its APY is null.
async fn staked(anchor: DateTime<Utc>) -> Store {
    let store = seeded().await;
    at(&store, SNAPSHOT, SNAPSHOT, SNAPSHOT + 45).await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checkpoint \
             (worker, mode, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
         VALUES ('epochs', 'live', 1, 100000, $1, 100000, 1), \
                ('baskets', 'live', 1, 100000, $1, 100000, 1)",
    )
    .bind(anchor)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    for (hotkey, netuid, alpha_stake) in [
        (KEY_4, 1, 1_000),
        (KEY_2, 1, 500),
        (KEY_4, 0, 700),
        (KEY_3, 2, 300),
    ] {
        stake(&store, hotkey, netuid, alpha_stake).await;
    }
    for hours in 1..=12 {
        epoch(&store, KEY_4, 1, anchor - TimeDelta::hours(hours)).await;
    }

    store
}

fn subnet(netuid: u16) -> String {
    format!("/subnets/{netuid}/validators")
}

fn subnets_of(hotkey: &str) -> String {
    format!("/validators/{hotkey}/subnets")
}

fn row(key: (&str, Value), stake: &str, net: Value, gross: Value) -> Value {
    let (field, value) = key;
    json!({ field: value, "stake": stake, "thirty_day_apy": net, "thirty_day_apy_gross": gross })
}

fn hotkey_row(hotkey: &str, stake: &str, net: Value, gross: Value) -> Value {
    row(("hotkey", json!(hotkey)), stake, net, gross)
}

fn netuid_row(netuid: u16, stake: &str, net: Value, gross: Value) -> Value {
    row(("netuid", json!(netuid)), stake, net, gross)
}

/// The squid's answer to every stake request of `staked()`, by path, each equal to ours. An
/// APY of 0 is the integer the squid's JavaScript writes.
fn answers() -> BTreeMap<String, (StatusCode, Value)> {
    let (none, apy) = (Value::Null, json!(EARNER_APY));
    let ok = |rows: Vec<Value>| (StatusCode::OK, Value::from(rows));

    BTreeMap::from([
        (
            subnet(0),
            ok(vec![hotkey_row(KEY_4, "700", none.clone(), none.clone())]),
        ),
        (
            subnet(1),
            ok(vec![
                hotkey_row(KEY_4, "1000", apy.clone(), apy.clone()),
                hotkey_row(KEY_2, "500", json!(0), json!(0)),
            ]),
        ),
        (
            subnet(2),
            ok(vec![hotkey_row(KEY_3, "300", none.clone(), none.clone())]),
        ),
        (
            subnets_of(KEY_4),
            ok(vec![
                netuid_row(1, "1000", apy.clone(), apy),
                netuid_row(0, "700", none.clone(), none.clone()),
            ]),
        ),
        (
            subnets_of(KEY_2),
            ok(vec![netuid_row(1, "500", json!(0), json!(0))]),
        ),
        (
            subnets_of(KEY_3),
            ok(vec![netuid_row(2, "300", none.clone(), none)]),
        ),
    ])
}

fn canned(answers: BTreeMap<String, (StatusCode, Value)>) -> Vec<(String, StatusCode, String)> {
    answers
        .into_iter()
        .map(|(path, (status, body))| (path, status, body.to_string()))
        .collect()
}

const BOTH: [Route; 2] = [Route::SubnetValidators, Route::ValidatorSubnets];

async fn diff_stakes(
    store: &Store,
    routes: &[Route],
    answers: BTreeMap<String, (StatusCode, Value)>,
) -> Vec<RouteReport> {
    let sides = Sides {
        ours: ours(store).await,
        squid: squid(canned(answers)).await,
    };

    diff(store, &sides, routes, now()).await.unwrap()
}

#[tokio::test]
async fn stake_routes_are_clean_inside_the_window() {
    let store = staked(anchor()).await;

    let reports = diff_stakes(&store, &BOTH, answers()).await;

    assert_eq!(
        render_text(&reports),
        "subnet_validators: snapshot 9491300, 3 requests, 0 differences, 0 documented deviations\n\
         validator_subnets: snapshot 9491300, 3 requests, 0 differences, 0 documented deviations, \
         seed 7\n\
         total: 0 differences, 0 documented deviations\n"
    );
}

#[tokio::test]
async fn an_apy_inside_the_tolerance_is_clean_and_one_outside_it_differs() {
    let store = staked(anchor()).await;
    let mut answers = answers();
    // The tolerance at 6,384 is 0.64.
    let (inside, outside) = (json!(6_383.9), json!(6_385.0));
    answers.insert(
        subnet(1),
        (
            StatusCode::OK,
            json!([
                hotkey_row(KEY_4, "1000", inside, outside.clone()),
                hotkey_row(KEY_2, "500", json!(0), json!(0)),
            ]),
        ),
    );

    let reports = diff_stakes(&store, &[Route::SubnetValidators], answers).await;

    let [
        Diff::Field {
            route: "subnet_validators",
            key,
            field: "thirty_day_apy_gross",
            ours,
            theirs,
        },
    ] = reports[0].diffs()
    else {
        panic!("{:?}", reports[0].diffs());
    };
    assert_eq!(key, &format!("netuid=1 hotkey={KEY_4}"));
    assert_eq!(theirs, &outside);
    assert!(apy_matches(ours.as_f64().unwrap(), EARNER_APY), "{ours}");
    assert_eq!(reports[0].deviations(), []);
}

#[tokio::test]
async fn a_null_apy_against_a_number_is_a_difference_either_way() {
    let store = staked(anchor()).await;
    let mut answers = answers();
    answers.insert(
        subnets_of(KEY_3),
        (
            StatusCode::OK,
            json!([netuid_row(2, "300", json!(0.5), Value::Null)]),
        ),
    );
    answers.insert(
        subnets_of(KEY_2),
        (
            StatusCode::OK,
            json!([netuid_row(1, "500", Value::Null, json!(0))]),
        ),
    );

    let reports = diff_stakes(&store, &[Route::ValidatorSubnets], answers).await;

    assert_eq!(
        render_text(&reports),
        format!(
            "validator_subnets: snapshot 9491300, 3 requests, 2 differences, 0 documented \
             deviations, seed 7\n  \
             netuid=1 hotkey={KEY_2} thirty_day_apy: ours 0.0, theirs null\n  \
             netuid=2 hotkey={KEY_3} thirty_day_apy: ours null, theirs 0.5\n\
             total: 2 differences, 0 documented deviations\n"
        )
    );
}

#[tokio::test]
async fn an_apy_that_differs_with_a_row_at_the_window_edge_is_a_documented_deviation() {
    let anchor = anchor();
    let store = staked(anchor).await;
    // Inside our window by 30 s. The squid's window starts with its clock, which has passed
    // the anchor by the time it answers.
    let at_the_edge = anchor - TimeDelta::days(30) + TimeDelta::seconds(30);
    epoch(&store, KEY_3, 2, at_the_edge).await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
         VALUES ($1, 99000, decode(repeat('04', 32), 'hex'), 0, 1000, 1000)",
    )
    .bind(at_the_edge)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut answers = answers();
    let ok = |rows: Value| (StatusCode::OK, rows);
    let none = || Value::Null;
    answers.insert(
        subnet(0),
        ok(json!([hotkey_row(KEY_4, "700", json!(0.1), none())])),
    );
    answers.insert(
        subnet(2),
        ok(json!([hotkey_row(KEY_3, "300", json!(0.5), json!(0.6))])),
    );
    answers.insert(
        subnets_of(KEY_3),
        ok(json!([netuid_row(2, "300", json!(0.5), json!(0.6))])),
    );
    // No epoch of this row is at the edge.
    answers.insert(
        subnets_of(KEY_2),
        ok(json!([netuid_row(1, "500", json!(0.25), json!(0))])),
    );

    let reports = diff_stakes(&store, &BOTH, answers).await;

    assert_eq!(
        render_text(&reports),
        format!(
            "subnet_validators: snapshot 9491300, 3 requests, 0 differences, 2 documented \
             deviations\n  \
             netuid=0 hotkey={KEY_4}: APY at an edge of the 30-day window, documented (D28)\n  \
             netuid=2 hotkey={KEY_3}: APY at an edge of the 30-day window, documented (D28)\n\
             validator_subnets: snapshot 9491300, 3 requests, 1 difference, 1 documented \
             deviation, seed 7\n  \
             netuid=1 hotkey={KEY_2} thirty_day_apy: ours 0.0, theirs 0.25\n  \
             netuid=2 hotkey={KEY_3}: APY at an edge of the 30-day window, documented (D28)\n\
             total: 1 difference, 3 documented deviations\n"
        )
    );
}

#[tokio::test]
async fn an_apy_that_differs_by_an_epoch_one_side_has_yet_to_commit_is_a_documented_deviation() {
    let anchor = anchor();
    let store = staked(anchor).await;
    // In our window, and not among the 12 epochs of the squid's answer.
    epoch(&store, KEY_4, 1, anchor - TimeDelta::seconds(12)).await;
    // Past the checkpoint our answer is anchored at, and the squid has counted it.
    epoch_in_block(&store, 100_001, KEY_3, 2, anchor + TimeDelta::seconds(1)).await;
    let mut answers = answers();
    let ok = |rows: Value| (StatusCode::OK, rows);
    answers.insert(
        subnet(2),
        ok(json!([hotkey_row(KEY_3, "300", json!(0.5), json!(0.6))])),
    );
    answers.insert(
        subnets_of(KEY_3),
        ok(json!([netuid_row(2, "300", json!(0.5), json!(0.6))])),
    );

    let reports = diff_stakes(&store, &BOTH, answers).await;

    assert_eq!(
        render_text(&reports),
        format!(
            "subnet_validators: snapshot 9491300, 3 requests, 0 differences, 2 documented \
             deviations\n  \
             netuid=1 hotkey={KEY_4}: APY at an edge of the 30-day window, documented (D28)\n  \
             netuid=2 hotkey={KEY_3}: APY at an edge of the 30-day window, documented (D28)\n\
             validator_subnets: snapshot 9491300, 3 requests, 0 differences, 2 documented \
             deviations, seed 7\n  \
             netuid=1 hotkey={KEY_4}: APY at an edge of the 30-day window, documented (D28)\n  \
             netuid=2 hotkey={KEY_3}: APY at an edge of the 30-day window, documented (D28)\n\
             total: 0 differences, 4 documented deviations\n"
        )
    );
}

#[tokio::test]
async fn a_squid_500_where_its_sql_fails_is_a_documented_deviation_and_any_other_500_differs() {
    let anchor = anchor();
    let store = staked(anchor).await;
    let full_take = full_take().to_ss58();
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO validator \
             (hotkey, name, take, global_weighted_stake, global_nominators, active_subnets, \
              snapshot_block) \
         VALUES (decode(repeat('05', 32), 'hex'), 'Full take', 65535, 100, 0, 1, 9491300)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    stake(&store, &full_take, 2, 100).await;
    for hours in 1..=10 {
        epoch(&store, &full_take, 2, anchor - TimeDelta::hours(hours)).await;
    }
    let failed = || (StatusCode::INTERNAL_SERVER_ERROR, json!({}));
    let mut answers = answers();
    answers.insert(subnet(1), failed());
    answers.insert(subnet(2), failed());
    answers.insert(subnets_of(&full_take), failed());
    // The epochs of the validator at a full take make subnet 2 measurable.
    answers.insert(
        subnets_of(KEY_3),
        (
            StatusCode::OK,
            json!([netuid_row(2, "300", json!(0), json!(0))]),
        ),
    );

    let reports = diff_stakes(&store, &BOTH, answers).await;

    assert_eq!(
        render_text(&reports),
        format!(
            "subnet_validators: snapshot 9491300, 3 requests, 1 difference, 1 documented \
             deviation\n  \
             netuid=1: ours rows, theirs HTTP 500\n  \
             netuid=2: squid HTTP 500 where its APY SQL fails, documented (D29)\n\
             validator_subnets: snapshot 9491300, 4 requests, 0 differences, 1 documented \
             deviation, seed 7\n  \
             hotkey={full_take}: squid HTTP 500 where its APY SQL fails, documented (D29)\n\
             total: 1 difference, 2 documented deviations\n"
        )
    );
}

#[tokio::test]
async fn a_squid_404_on_a_request_its_sql_fails_on_is_a_difference() {
    let anchor = anchor();
    let store = staked(anchor).await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE validator SET take = 65535 WHERE name = 'Top'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut answers = answers();
    answers.remove(&subnet(1));

    let reports = diff_stakes(&store, &[Route::SubnetValidators], answers).await;

    assert_eq!(
        reports[0].diffs(),
        [Diff::Status {
            route: "subnet_validators",
            key: "netuid=1".to_owned(),
            ours: Reply::Rows,
            theirs: Reply::Http(404),
        }]
    );
    assert_eq!(reports[0].deviations(), []);
}

#[tokio::test]
async fn stakes_in_a_tie_in_the_other_order_are_documented_deviations() {
    let store = staked(anchor()).await;
    stake(&store, KEY_3, 1, 500).await;
    let mut answers = answers();
    let apy = json!(EARNER_APY);
    answers.insert(
        subnet(1),
        (
            StatusCode::OK,
            json!([
                hotkey_row(KEY_4, "1000", apy.clone(), apy),
                hotkey_row(KEY_3, "500", json!(0), json!(0)),
                hotkey_row(KEY_2, "500", json!(0), json!(0)),
            ]),
        ),
    );

    let reports = diff_stakes(&store, &[Route::SubnetValidators], answers).await;

    assert_eq!(
        render_text(&reports),
        format!(
            "subnet_validators: snapshot 9491300, 3 requests, 0 differences, 2 documented \
             deviations\n  \
             netuid=1 hotkey={KEY_2}: order within a tie, documented (D28)\n  \
             netuid=1 hotkey={KEY_3}: order within a tie, documented (D28)\n\
             total: 0 differences, 2 documented deviations\n"
        )
    );
}

#[tokio::test]
async fn a_failed_validators_of_ours_leaves_no_hotkeys_to_sample() {
    let store = staked(anchor()).await;
    let sides = Sides {
        ours: squid(Vec::<(&str, StatusCode, String)>::new()).await,
        squid: squid(canned(answers())).await,
    };

    let reports = diff(&store, &sides, &[Route::ValidatorSubnets], now())
        .await
        .unwrap();

    assert_eq!(
        render_text(&reports),
        "validator_subnets: snapshot 9491300, 0 requests, 1 difference, 0 documented deviations, \
         seed 7\n  \
         no hotkeys to sample, our /validators: HTTP 404\n\
         total: 1 difference, 0 documented deviations\n"
    );
}

#[tokio::test]
async fn an_empty_validators_of_ours_leaves_no_hotkeys_to_sample() {
    let store = staked(anchor()).await;
    let sides = Sides {
        ours: squid(vec![("/validators", StatusCode::OK, "[]".to_owned())]).await,
        squid: squid(canned(answers())).await,
    };

    let reports = diff(&store, &sides, &[Route::ValidatorSubnets], now())
        .await
        .unwrap();

    assert_eq!(
        render_text(&reports),
        "validator_subnets: snapshot 9491300, 0 requests, 1 difference, 0 documented deviations, \
         seed 7\n  \
         no hotkeys to sample, our /validators: failed (the array is empty)\n\
         total: 1 difference, 0 documented deviations\n"
    );
}

#[tokio::test]
async fn renders_a_clean_run_of_every_route_as_text_and_as_one_json_line() {
    let store = staked(anchor()).await;
    let mut routes = canned(answers());
    routes.extend([
        ("/pools".to_owned(), StatusCode::OK, BLOCK_11.to_owned()),
        (
            "/validators".to_owned(),
            StatusCode::OK,
            validators_body([TOP, TWO, THREE]),
        ),
        (
            "/v1/subnet-identities".to_owned(),
            StatusCode::OK,
            identities_body("Apex"),
        ),
    ]);
    let sides = Sides {
        ours: ours(&store).await,
        squid: squid(routes).await,
    };

    let reports = diff(&store, &sides, Route::value_variants(), now())
        .await
        .unwrap();

    assert_eq!(
        render_text(&reports),
        "pools: aligned at block 11, 0 differences, 0 documented deviations\n\
         validators: snapshot 9491300, 0 differences, 0 documented deviations\n\
         subnet_identities: snapshot 9491300, 0 differences, 0 documented deviations\n\
         subnet_validators: snapshot 9491300, 3 requests, 0 differences, 0 documented deviations\n\
         validator_subnets: snapshot 9491300, 3 requests, 0 differences, 0 documented deviations, \
         seed 7\n\
         total: 0 differences, 0 documented deviations\n"
    );
    assert_eq!(
        render_json(tip(), SEED, &Ok(reports)),
        concat!(
            r#"{"at":"2025-11-12T16:00:00Z","seed":7,"routes":["#,
            r#"{"route":"pools","block":11,"differences":0,"deviations":0,"skipped":null},"#,
            r#"{"route":"validators","block":9491300,"differences":0,"deviations":0,"skipped":null},"#,
            r#"{"route":"subnet_identities","block":9491300,"differences":0,"deviations":0,"skipped":null},"#,
            r#"{"route":"subnet_validators","block":9491300,"requests":3,"differences":0,"deviations":0,"skipped":null},"#,
            r#"{"route":"validator_subnets","block":9491300,"requests":3,"differences":0,"deviations":0,"skipped":null}],"#,
            r#""differences":0,"diffs":[],"deviations":0,"documented":[],"skipped":0}"#,
        )
    );
}
