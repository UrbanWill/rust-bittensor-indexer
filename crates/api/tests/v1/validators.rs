//! `GET /v1/validators`.

use crate::{db, get, support};
use axum::http::StatusCode;
use bt_store::Store;
use serde::Deserialize;

/// The `//Alice` development account.
const ALICE: [u8; 32] = [
    0xd4, 0x35, 0x93, 0xc7, 0x15, 0xfd, 0xd3, 0x1c, 0x61, 0x14, 0x1a, 0xbd, 0x04, 0xa9, 0x9f, 0xd6,
    0x82, 0x2c, 0x85, 0x58, 0x85, 0x4c, 0xcd, 0xe3, 0x9a, 0x56, 0x84, 0xe7, 0xa5, 0x6d, 0xa2, 0x7d,
];

/// The SS58 prefix-42 addresses of `ALICE` and of the keys of 32 equal bytes, computed apart from
/// this code base.
const ALICE_SS58: &str = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY";
const KEY_2: &str = "5C7LYpP2ZH3tpKbvVvwiVe54AapxErdPBbvkYhe6y9ZBkqWt";
const KEY_3: &str = "5C8etthaGJi5SkQeEDSaK32ABBjkhwDeK9ksQCTLEGM3EH14";
const KEY_4: &str = "5C9yEy27yLNG5BDMxVwS8RyGBneZB1ouShazFhGZVP8thK5z";
const KEY_9: &str = "5CGYyLcrWUfBDKExbvRjDQinEoCZWQmD6SjaXBLhny6A2wjE";

/// A `validator` row: `(hotkey, name, global_weighted_stake, global_nominators,
/// active_subnets)`.
type ValidatorRow = ([u8; 32], Option<&'static str>, &'static str, i32, i32);

/// Three stakes tie at 5,000, and the hotkey of 1s, which sorts first, has a stake of 0. The
/// largest stake is 2^64 + 4, past `u64`.
const ROWS: &[ValidatorRow] = &[
    ([9; 32], None, "5000", 0, 0),
    (ALICE, Some("Alice"), "5000", 1, 64),
    ([1; 32], Some("Zero"), "0", 5, 5),
    ([4; 32], None, "1", 2, 0),
    ([2; 32], Some("Tie low"), "5000", 7, 1),
    ([3; 32], Some("Alpha"), "18446744073709551620", 12, 3),
];

async fn seeded(rows: &[ValidatorRow]) -> Store {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    for &(hotkey, name, stake, nominators, active_subnets) in rows {
        sqlx::query(
            "INSERT INTO validator \
                 (hotkey, name, take, global_weighted_stake, global_nominators, active_subnets, \
                  snapshot_block) \
             VALUES ($1, $2, 0, $3::numeric, $4, $5, 1)",
        )
        .bind(hotkey.as_slice())
        .bind(name)
        .bind(stake)
        .bind(nominators)
        .bind(active_subnets)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();

    store
}

#[derive(Debug, Deserialize)]
struct Ranked {
    hotkey: String,
    rank: u32,
}

#[tokio::test]
async fn validators_ranks_by_stake_and_leaves_out_a_stake_of_0() {
    let store = seeded(ROWS).await;

    let answer = get(store, "/v1/validators").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
    insta::assert_snapshot!(answer.body);
}

#[tokio::test]
async fn validators_rank_breaks_ties_by_hotkey() {
    let store = seeded(&[
        (ALICE, None, "7", 0, 0),
        ([9; 32], None, "7", 0, 0),
        ([4; 32], None, "8", 0, 0),
        ([3; 32], None, "7", 0, 0),
        ([2; 32], None, "7", 0, 0),
    ])
    .await;

    let answer = get(store, "/v1/validators").await;

    let ranked: Vec<Ranked> = support::data(&answer.body)
        .into_iter()
        .map(|row| serde_json::from_value(row).unwrap())
        .collect();
    let ranked: Vec<(&str, u32)> = ranked
        .iter()
        .map(|row| (row.hotkey.as_str(), row.rank))
        .collect();
    assert_eq!(
        ranked,
        [
            (KEY_4, 1),
            (KEY_2, 2),
            (KEY_3, 3),
            (KEY_9, 4),
            (ALICE_SS58, 5)
        ]
    );
}

#[tokio::test]
async fn validators_answers_an_empty_list_when_no_validator_has_stake() {
    let store = seeded(&[([1; 32], Some("Zero"), "0", 5, 5)]).await;

    let answer = get(store, "/v1/validators").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(
        answer.body,
        r#"{"data":[],"as_of":{"block":null,"time":null,"sources":{"validators":null}},"next_cursor":null}"#
    );
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
}
