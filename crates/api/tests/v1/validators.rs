//! `GET /v1/validators` and `GET /v1/validators/{hotkey}`.

use crate::support::{self, caught_up};
use crate::{db, get};
use axum::http::StatusCode;
use bt_api::{ApiConfig, router};
use bt_store::Store;
use serde_json::{Value, json};

/// The `//Alice` development account.
const ALICE: [u8; 32] = [
    0xd4, 0x35, 0x93, 0xc7, 0x15, 0xfd, 0xd3, 0x1c, 0x61, 0x14, 0x1a, 0xbd, 0x04, 0xa9, 0x9f, 0xd6,
    0x82, 0x2c, 0x85, 0x58, 0x85, 0x4c, 0xcd, 0xe3, 0x9a, 0x56, 0x84, 0xe7, 0xa5, 0x6d, 0xa2, 0x7d,
];

/// The SS58 prefix-42 addresses of `ALICE` and of the keys of 32 equal bytes, computed apart from
/// this code base.
const ALICE_SS58: &str = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY";
const KEY_1: &str = "5C62Ck4UrFPiBtoCmeSrgF7x9yv9mn38446dhCpsi2mLHiFT";
const KEY_2: &str = "5C7LYpP2ZH3tpKbvVvwiVe54AapxErdPBbvkYhe6y9ZBkqWt";
const KEY_3: &str = "5C8etthaGJi5SkQeEDSaK32ABBjkhwDeK9ksQCTLEGM3EH14";
const KEY_4: &str = "5C9yEy27yLNG5BDMxVwS8RyGBneZB1ouShazFhGZVP8thK5z";
const KEY_9: &str = "5CGYyLcrWUfBDKExbvRjDQinEoCZWQmD6SjaXBLhny6A2wjE";

/// A `validator` row: `(hotkey, name, weighted_stake, nominators,
/// active_subnets, rank)`.
type ValidatorRow = (
    [u8; 32],
    Option<&'static str>,
    &'static str,
    i32,
    i32,
    Option<i32>,
);

/// The rows as the `validators` job stores them: three stakes tie at 5,000 and rank by hotkey,
/// and the stake of 0 has no rank. The largest stake is 2^64 + 4, past `u64`.
const ROWS: &[ValidatorRow] = &[
    ([9; 32], None, "5000", 0, 0, Some(3)),
    (ALICE, Some("Alice"), "5000", 1, 64, Some(4)),
    ([1; 32], Some("Zero"), "0", 5, 5, None),
    ([4; 32], None, "1", 2, 0, Some(5)),
    ([2; 32], Some("Tie low"), "5000", 7, 1, Some(2)),
    (
        [3; 32],
        Some("Alpha"),
        "18446744073709551620",
        12,
        3,
        Some(1),
    ),
];

async fn seeded(rows: &[ValidatorRow]) -> Store {
    let (store, _) = db::migrated().await;
    insert(&store, rows).await;

    store
}

async fn insert(store: &Store, rows: &[ValidatorRow]) {
    let mut tx = store.begin().await.unwrap();
    for &(hotkey, name, stake, nominators, active_subnets, rank) in rows {
        sqlx::query(
            "INSERT INTO validator \
                 (hotkey, name, take, weighted_stake, nominators, active_subnets, \
                  updated_block, rank) \
             VALUES ($1, $2, 0, $3::numeric, $4, $5, 1, $6)",
        )
        .bind(hotkey.as_slice())
        .bind(name)
        .bind(stake)
        .bind(nominators)
        .bind(active_subnets)
        .bind(rank)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

/// Each row of each page as its hotkey and its rank.
fn ranked(pages: &[Vec<Value>]) -> Vec<Vec<(String, u64)>> {
    let ranked = |row: &Value| {
        let hotkey = row.get("hotkey").and_then(Value::as_str).unwrap();
        (
            hotkey.to_owned(),
            row.get("rank").and_then(Value::as_u64).unwrap(),
        )
    };
    pages
        .iter()
        .map(|page| page.iter().map(ranked).collect())
        .collect()
}

fn app(store: &Store) -> axum::Router {
    router(support::state(store.clone(), ApiConfig::default()))
}

fn at(hotkey: &str, rank: u64) -> (String, u64) {
    (hotkey.to_owned(), rank)
}

const NOT_FOUND: &str = r#"{"detail":"validator not found","status":404,"title":"Not Found","type":"/problems/not-found"}"#;

fn bad_request(name: &str, detail: &str) -> String {
    format!(
        r#"{{"detail":"{detail}","invalid_params":[{{"name":"{name}","reason":"{detail}"}}],"status":400,"title":"Bad Request","type":"/problems/invalid-parameter"}}"#
    )
}

#[tokio::test]
async fn validators_lists_the_ranked_validators_by_rank_and_leaves_out_a_stake_of_0() {
    let store = seeded(ROWS).await;

    let answer = get(store, "/v1/validators").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
    insta::assert_snapshot!(answer.body);
}

#[tokio::test]
async fn validators_answers_an_empty_list_when_no_validator_has_stake() {
    let store = seeded(&[([1; 32], Some("Zero"), "0", 5, 5, None)]).await;

    let answer = get(store, "/v1/validators").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(
        answer.body,
        r#"{"data":[],"as_of":{"block":null,"time":null,"sources":{"validators":null}},"next_cursor":null}"#
    );
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
}

#[tokio::test]
async fn validators_pages_follow_the_cursor_to_the_last_rank() {
    let store = seeded(ROWS).await;

    let pages = support::pages(app(&store), "/v1/validators?limit=2").await;
    let exact_fit = support::pages(app(&store), "/v1/validators?limit=5").await;

    assert_eq!(
        ranked(&pages),
        [
            vec![at(KEY_3, 1), at(KEY_2, 2)],
            vec![at(KEY_9, 3), at(ALICE_SS58, 4)],
            vec![at(KEY_4, 5)],
        ]
    );
    assert_eq!(exact_fit.len(), 1);
    assert_eq!(exact_fit.first().unwrap().len(), 5);
}

#[tokio::test]
async fn validators_min_stake_rao_keeps_the_validators_with_that_stake_or_more() {
    let store = seeded(ROWS).await;

    let at_5000 = support::pages(app(&store), "/v1/validators?min_stake_rao=5000").await;
    let above = support::pages(app(&store), "/v1/validators?min_stake_rao=5001").await;
    let paged = support::pages(app(&store), "/v1/validators?min_stake_rao=5000&limit=3").await;
    let none = support::pages(
        app(&store),
        "/v1/validators?min_stake_rao=18446744073709551621",
    )
    .await;

    let four = [at(KEY_3, 1), at(KEY_2, 2), at(KEY_9, 3), at(ALICE_SS58, 4)];
    assert_eq!(ranked(&at_5000), [four.to_vec()]);
    assert_eq!(ranked(&above), [vec![at(KEY_3, 1)]]);
    assert_eq!(
        ranked(&paged),
        [
            four.get(..3).unwrap().to_vec(),
            four.get(3..).unwrap().to_vec()
        ]
    );
    assert_eq!(ranked(&none), [Vec::<(String, u64)>::new()]);
}

/// 1,001 validators, of ranks 1 to 1,001.
#[tokio::test]
async fn validators_serves_100_rows_by_default_and_1000_at_most() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO validator \
             (hotkey, take, weighted_stake, nominators, active_subnets, \
              updated_block, rank) \
         SELECT sha256(i::text::bytea), 0, 2000 - i, 0, 0, 1, i FROM generate_series(1, 1001) i",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let ranks = |body: &str| -> Vec<u64> {
        let ranks = support::data(body);
        ranks
            .iter()
            .map(|row| row.get("rank").and_then(Value::as_u64).unwrap())
            .collect()
    };
    let cursor = |body: &str| -> Value {
        let body: Value = serde_json::from_str(body).unwrap();
        body.get("next_cursor").unwrap().clone()
    };

    let default = get(store.clone(), "/v1/validators").await;
    let most = get(store.clone(), "/v1/validators?limit=1000").await;
    let last = get(store.clone(), "/v1/validators?limit=1000&cursor=02000003e8").await;

    assert_eq!(ranks(&default.body), (1..=100).collect::<Vec<u64>>());
    assert_eq!(cursor(&default.body), json!("0200000064"));
    assert_eq!(ranks(&most.body), (1..=1_000).collect::<Vec<u64>>());
    assert_eq!(cursor(&most.body), json!("02000003e8"));
    assert_eq!(ranks(&last.body), [1_001]);
    assert_eq!(cursor(&last.body), Value::Null);
    for limit in ["1001", "0", "-1", "ten", "", "%2B5", "+5", "%205"] {
        let answer = get(store.clone(), &format!("/v1/validators?limit={limit}")).await;

        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{limit}");
        assert_eq!(
            answer.header("content-type"),
            Some("application/problem+json"),
            "{limit}"
        );
        assert_eq!(
            answer.body,
            bad_request("limit", "limit must be a whole number from 1 to 1000"),
            "{limit}"
        );
        assert_eq!(answer.header("etag"), None, "{limit}");
    }
}

/// `010007` is the cursor that `GET /v1/subnets` gives after netuid 7.
#[tokio::test]
async fn validators_answers_400_for_a_cursor_or_a_filter_it_cannot_read() {
    let store = seeded(ROWS).await;

    for (query, detail) in [
        ("cursor=zz", "cursor is not a next_cursor of this route"),
        ("cursor=", "cursor is not a next_cursor of this route"),
        ("cursor=010007", "cursor is not a next_cursor of this route"),
        (
            "min_stake_rao=1.5",
            "min_stake_rao must be a whole number of rao",
        ),
        (
            "min_stake_rao=-1",
            "min_stake_rao must be a whole number of rao",
        ),
        (
            "min_stake_rao=lots",
            "min_stake_rao must be a whole number of rao",
        ),
        (
            "min_stake_rao=%2B1",
            "min_stake_rao must be a whole number of rao",
        ),
    ] {
        let answer = get(store.clone(), &format!("/v1/validators?{query}")).await;

        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{query}");
        let name = query.split('=').next().unwrap();
        assert_eq!(answer.body, bad_request(name, detail), "{query}");
    }
}

/// Between two pages the `validators` job writes a snapshot in which the first and the third
/// validator changed places. The cursor holds the rank of the last row, so the second page
/// holds ranks 3 and 4 of the new snapshot, and the validator of rank 1 on the first page is
/// there again at rank 3. `as_of.block` moved from 9,491,300 to 9,491,400.
#[tokio::test]
async fn a_cursor_continues_at_the_next_rank_of_a_newer_snapshot() {
    let store = seeded(ROWS).await;
    caught_up(&store).await;
    let block = |body: &str| -> Value {
        let body: Value = serde_json::from_str(body).unwrap();
        body.pointer("/as_of/block").unwrap().clone()
    };
    let first = get(store.clone(), "/v1/validators?limit=2").await;
    assert_eq!(
        ranked(&[support::data(&first.body)]),
        [vec![at(KEY_3, 1), at(KEY_2, 2)]]
    );
    assert_eq!(block(&first.body), json!(9_491_300));

    let mut tx = store.begin().await.unwrap();
    for statement in [
        "DELETE FROM validator",
        "UPDATE checkpoint SET last_block = 9491400, last_block_ts = '2026-11-12T16:21:12Z', \
             updated_at = now() \
         WHERE worker = 'validators'",
    ] {
        sqlx::query(statement).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    insert(
        &store,
        &[
            ([9; 32], None, "9000", 0, 0, Some(1)),
            ([2; 32], None, "5000", 0, 0, Some(2)),
            ([3; 32], None, "4000", 0, 0, Some(3)),
            (ALICE, None, "3000", 0, 0, Some(4)),
            ([4; 32], None, "1", 0, 0, Some(5)),
        ],
    )
    .await;

    let second = get(store, "/v1/validators?limit=2&cursor=0200000002").await;

    assert_eq!(
        ranked(&[support::data(&second.body)]),
        [vec![at(KEY_3, 3), at(ALICE_SS58, 4)]]
    );
    assert_eq!(block(&second.body), json!(9_491_400));
}

#[tokio::test]
async fn validator_answers_one_validator_by_its_hotkey() {
    let store = seeded(ROWS).await;

    let ranked = get(store.clone(), &format!("/v1/validators/{KEY_3}")).await;
    let without_stake = get(store.clone(), &format!("/v1/validators/{KEY_1}")).await;

    assert_eq!(ranked.status, StatusCode::OK);
    assert_eq!(ranked.header("cache-control"), Some("public, max-age=12"));
    assert!(ranked.header("etag").is_some());
    assert_eq!(
        ranked.body,
        concat!(
            r#"{"data":{"hotkey":"5C8etthaGJi5SkQeEDSaK32ABBjkhwDeK9ksQCTLEGM3EH14","name":"Alpha","#,
            r#""weighted_stake_rao":"18446744073709551620","nominators":12,"active_subnets":3,"rank":1},"#,
            r#""as_of":{"block":null,"time":null,"sources":{"validators":null}}}"#
        )
    );
    assert_eq!(
        without_stake.body,
        concat!(
            r#"{"data":{"hotkey":"5C62Ck4UrFPiBtoCmeSrgF7x9yv9mn38446dhCpsi2mLHiFT","name":"Zero","#,
            r#""weighted_stake_rao":"0","nominators":5,"active_subnets":5,"rank":null},"#,
            r#""as_of":{"block":null,"time":null,"sources":{"validators":null}}}"#
        )
    );
}

#[tokio::test]
async fn validator_answers_404_for_an_unknown_hotkey_and_400_for_a_malformed_one() {
    let store = seeded(&[([9; 32], None, "5000", 0, 0, Some(1))]).await;

    let not_found = get(store.clone(), &format!("/v1/validators/{KEY_4}")).await;
    let malformed = get(store, "/v1/validators/not-a-hotkey").await;

    assert_eq!(not_found.status, StatusCode::NOT_FOUND);
    assert_eq!(
        not_found.header("content-type"),
        Some("application/problem+json")
    );
    assert_eq!(not_found.body, NOT_FOUND);
    assert_eq!(not_found.header("etag"), None);
    assert_eq!(not_found.header("cache-control"), None);
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        malformed.body,
        bad_request("hotkey", "the hotkey is not an SS58 address with prefix 42")
    );
}
