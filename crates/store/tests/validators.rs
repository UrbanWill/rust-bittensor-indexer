#![allow(clippy::unwrap_used)]
//! The `validator` and `validator_subnet` replace against a real database.

use bt_test_support::db as support;

use bt_domain::{
    Alpha, BlockHash, BlockNumber, BlockRef, BlockState, Coldkey, Hotkey, NetUid, RaoSum, SpecAt,
    SpecVersion, Take, Timestamp, ValidatorRow, ValidatorSnapshot, ValidatorSubnetRow, Validators,
};
use bt_store::{Page, Store, StoreError, replace_validators};
use chrono::DateTime;
use sqlx::{Connection, PgConnection};

fn validators(block: u32, rows: Vec<ValidatorRow>, subnets: Vec<ValidatorSubnetRow>) -> Validators {
    Validators {
        state: BlockState {
            at: BlockRef {
                number: BlockNumber::new(block),
                hash: BlockHash([7; 32]),
                spec: SpecAt {
                    executed_by: SpecVersion::new(490),
                    state: SpecVersion::new(490),
                },
            },
            ts: Timestamp(DateTime::from_timestamp(1_762_000_000, 0).unwrap()),
        },
        snapshot: ValidatorSnapshot { rows, subnets },
    }
}

fn row(hotkey: u8, n: u32) -> ValidatorRow {
    ValidatorRow {
        hotkey: Hotkey::new([hotkey; 32]),
        owner: Some(Coldkey::new([hotkey + 100; 32])),
        name: Some(format!("validator {hotkey}")),
        take: Take::new(u16::try_from(n + 1).unwrap()),
        weighted_stake: RaoSum::new(u128::from(n + 2)),
        nominators: n + 3,
        active_subnets: n + 4,
    }
}

fn subnet(hotkey: u8, netuid: u16, alpha_stake: u64) -> ValidatorSubnetRow {
    ValidatorSubnetRow {
        hotkey: Hotkey::new([hotkey; 32]),
        netuid: NetUid::new(netuid),
        alpha_stake: Alpha::new(alpha_stake),
    }
}

fn edges() -> Validators {
    let rows = vec![
        ValidatorRow {
            hotkey: Hotkey::new([1; 32]),
            owner: Some(Coldkey::new([2; 32])),
            name: Some("Ωmega ✓ 検証者".to_owned()),
            take: Take::new(u16::MAX),
            weighted_stake: RaoSum::new(u128::MAX),
            nominators: u32::try_from(i32::MAX).unwrap(),
            active_subnets: 65_536,
        },
        ValidatorRow {
            hotkey: Hotkey::new([3; 32]),
            owner: None,
            name: None,
            take: Take::ZERO,
            weighted_stake: RaoSum::ZERO,
            nominators: 0,
            active_subnets: 1,
        },
        ValidatorRow {
            hotkey: Hotkey::new([4; 32]),
            owner: Some(Coldkey::new([5; 32])),
            name: None,
            take: Take::new(11_796),
            weighted_stake: RaoSum::new(u128::from(u64::MAX) + 1),
            nominators: 7,
            active_subnets: 8,
        },
    ];
    let subnets = vec![
        subnet(1, 0, u64::try_from(i64::MAX).unwrap()),
        subnet(1, 65_535, 9),
        subnet(3, 12, 1),
        subnet(4, 64, 10),
    ];
    validators(4_294_967, rows, subnets)
}

async fn replace(store: &Store, v: &Validators) -> Result<(), StoreError> {
    let mut tx = store.begin().await?;
    replace_validators(&mut tx, v).await?;
    tx.commit().await?;
    Ok(())
}

async fn stored(store: &Store) -> (Vec<BlockNumber>, ValidatorSnapshot) {
    let (mut blocks, rows): (Vec<_>, Vec<_>) =
        store.validators().await.unwrap().into_iter().unzip();
    let (subnet_blocks, subnets): (Vec<_>, Vec<_>) =
        store.validator_subnets().await.unwrap().into_iter().unzip();
    blocks.extend(subnet_blocks);
    blocks.dedup();
    (blocks, ValidatorSnapshot { rows, subnets })
}

/// A validator with `stake` and no other value.
fn staked(hotkey: u8, stake: u128) -> ValidatorRow {
    ValidatorRow {
        weighted_stake: RaoSum::new(stake),
        ..row(hotkey, 0)
    }
}

/// The rank of each stored validator, by the first byte of its hotkey.
async fn ranks(store: &Store) -> Vec<(i32, Option<i32>)> {
    let mut tx = store.begin().await.unwrap();

    sqlx::query_as("SELECT get_byte(hotkey, 0), rank FROM validator ORDER BY hotkey")
        .fetch_all(&mut *tx)
        .await
        .unwrap()
}

/// Four stakes tie at 7 and rank by hotkey, whatever order the snapshot holds them in. The
/// stake of 0 has no rank.
#[tokio::test]
async fn a_snapshot_ranks_its_validators_by_stake_and_equal_ones_by_hotkey() {
    let (store, _) = support::migrated().await;
    let rows = vec![
        staked(5, 7),
        staked(9, 7),
        staked(1, 0),
        staked(4, 8),
        staked(3, 7),
        staked(2, 7),
    ];

    replace(&store, &validators(100, rows, Vec::new()))
        .await
        .unwrap();

    assert_eq!(
        ranks(&store).await,
        [
            (1, None),
            (2, Some(2)),
            (3, Some(3)),
            (4, Some(1)),
            (5, Some(4)),
            (9, Some(5))
        ]
    );
}

#[tokio::test]
async fn the_next_snapshot_ranks_its_own_validators_from_1() {
    let (store, _) = support::migrated().await;
    let first = vec![staked(2, 9), staked(3, 5), staked(4, 1)];
    replace(&store, &validators(100, first, Vec::new()))
        .await
        .unwrap();

    let next = vec![staked(3, 50), staked(4, 60), staked(6, 0)];
    replace(&store, &validators(200, next, Vec::new()))
        .await
        .unwrap();

    assert_eq!(ranks(&store).await, [(3, Some(2)), (4, Some(1)), (6, None)]);
}

/// The first and the last validator change places, and each takes the rank the other held in
/// one write.
#[tokio::test]
async fn validators_that_pass_each_other_swap_ranks() {
    let (store, _) = support::migrated().await;
    let first = vec![staked(2, 9), staked(3, 5), staked(4, 1)];
    replace(&store, &validators(100, first, Vec::new()))
        .await
        .unwrap();

    let next = vec![staked(2, 1), staked(3, 5), staked(4, 9)];
    replace(&store, &validators(200, next, Vec::new()))
        .await
        .unwrap();

    assert_eq!(
        ranks(&store).await,
        [(2, Some(3)), (3, Some(2)), (4, Some(1))]
    );
}

/// The rows each table inserted, updated, and deleted in the transaction so far, for each table
/// that wrote one.
async fn written(tx: &mut sqlx::PgConnection) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT relname::text, n_tup_ins + n_tup_upd + n_tup_del FROM pg_stat_xact_user_tables \
         WHERE relname IN ('validator', 'validator_subnet') \
             AND n_tup_ins + n_tup_upd + n_tup_del > 0 \
         ORDER BY relname",
    )
    .fetch_all(tx)
    .await
    .unwrap()
}

/// The next snapshot changes the take of one validator, the stake of another, removes a third
/// with its stake, and adds a fourth. Only those rows are written, and every other row keeps the
/// block it was written at.
#[tokio::test]
async fn a_snapshot_writes_only_the_rows_that_changed() {
    let (store, _) = support::migrated().await;
    let old = validators(
        9_490_000,
        vec![row(1, 10), row(2, 20), row(3, 30), row(4, 40)],
        vec![
            subnet(1, 1, 100),
            subnet(2, 1, 200),
            subnet(3, 1, 300),
            subnet(4, 2, 400),
        ],
    );
    replace(&store, &old).await.unwrap();
    let new = validators(
        9_490_100,
        vec![
            row(1, 10),
            ValidatorRow {
                take: Take::new(7),
                ..row(2, 20)
            },
            row(3, 30),
            row(5, 50),
        ],
        vec![
            subnet(1, 1, 100),
            subnet(2, 1, 200),
            subnet(3, 1, 301),
            subnet(5, 1, 500),
        ],
    );

    let mut tx = store.begin().await.unwrap();
    replace_validators(&mut tx, &new).await.unwrap();
    let counts = written(&mut tx).await;
    tx.commit().await.unwrap();

    let (old_block, new_block) = (BlockNumber::new(9_490_000), BlockNumber::new(9_490_100));
    assert_eq!(
        counts,
        [
            ("validator".to_owned(), 3),
            ("validator_subnet".to_owned(), 3)
        ]
    );
    assert_eq!(
        store.validators().await.unwrap(),
        [
            (old_block, row(1, 10)),
            (new_block, new.snapshot.rows[1].clone()),
            (old_block, row(3, 30)),
            (new_block, row(5, 50)),
        ]
    );
    assert_eq!(
        store.validator_subnets().await.unwrap(),
        [
            (old_block, subnet(1, 1, 100)),
            (old_block, subnet(2, 1, 200)),
            (new_block, subnet(3, 1, 301)),
            (new_block, subnet(5, 1, 500)),
        ]
    );
}

/// A second write of the same snapshot writes no row.
#[tokio::test]
async fn the_same_snapshot_again_writes_nothing() {
    let (store, _) = support::migrated().await;
    let v = edges();
    replace(&store, &v).await.unwrap();

    let mut tx = store.begin().await.unwrap();
    replace_validators(&mut tx, &v).await.unwrap();
    let counts = written(&mut tx).await;
    tx.commit().await.unwrap();

    assert_eq!(counts, []);
    assert_eq!(
        stored(&store).await,
        (vec![BlockNumber::new(4_294_967)], v.snapshot)
    );
}

#[tokio::test]
async fn the_list_reads_the_validators_of_a_page_by_rank_and_by_stake() {
    let (store, _) = support::migrated().await;
    let rows = vec![staked(5, 7), staked(9, 7), staked(1, 0), staked(4, 8)];
    replace(&store, &validators(100, rows, Vec::new()))
        .await
        .unwrap();
    let hotkeys = |rows: Vec<bt_store::RankedValidator>| -> Vec<(u8, Option<u32>)> {
        rows.into_iter()
            .map(|validator| (validator.row.hotkey.bytes()[0], validator.rank))
            .collect()
    };

    let all = store
        .staked_validators(Page::first(10), RaoSum::new(0))
        .await
        .unwrap();
    let after_1 = store
        .staked_validators(
            Page {
                after: Some(1),
                limit: 1,
            },
            RaoSum::ZERO,
        )
        .await
        .unwrap();
    let at_8 = store
        .staked_validators(Page::first(10), RaoSum::new(8))
        .await
        .unwrap();
    let one = store.validator(Hotkey::new([1; 32])).await.unwrap();
    let unknown = store.validator(Hotkey::new([77; 32])).await.unwrap();

    assert_eq!(hotkeys(all), [(4, Some(1)), (5, Some(2)), (9, Some(3))]);
    assert_eq!(hotkeys(after_1), [(5, Some(2))]);
    assert_eq!(hotkeys(at_8), [(4, Some(1))]);
    assert_eq!(hotkeys(one.into_iter().collect()), [(1, None)]);
    assert_eq!(unknown, None);
}

#[tokio::test]
async fn a_snapshot_reads_back_column_for_column() {
    let (store, _) = support::migrated().await;
    let v = edges();

    replace(&store, &v).await.unwrap();

    assert_eq!(
        stored(&store).await,
        (vec![BlockNumber::new(4_294_967)], v.snapshot)
    );
}

#[tokio::test]
async fn a_replace_leaves_only_the_new_snapshot() {
    let (store, _) = support::migrated().await;
    let old = validators(
        9_490_000,
        vec![row(1, 10), row(2, 20)],
        vec![subnet(1, 1, 100), subnet(2, 1, 200), subnet(2, 2, 201)],
    );
    let new = validators(
        9_490_100,
        vec![row(2, 30), row(3, 40)],
        vec![subnet(2, 1, 300), subnet(3, 5, 400)],
    );
    replace(&store, &old).await.unwrap();

    replace(&store, &new).await.unwrap();

    assert_eq!(
        stored(&store).await,
        (vec![BlockNumber::new(9_490_100)], new.snapshot)
    );
}

#[tokio::test]
async fn a_failed_replace_leaves_the_old_snapshot() {
    let (store, _) = support::migrated().await;
    let old = validators(9_490_000, vec![row(1, 10)], vec![subnet(1, 1, 100)]);
    let duplicate_subnet = validators(
        9_490_100,
        vec![row(2, 20)],
        vec![subnet(2, 1, 200), subnet(2, 1, 201)],
    );
    replace(&store, &old).await.unwrap();

    let err = replace(&store, &duplicate_subnet).await.unwrap_err();

    assert!(matches!(err, StoreError::Db(_)), "{err:?}");
    assert_eq!(
        stored(&store).await,
        (vec![BlockNumber::new(9_490_000)], old.snapshot)
    );
}

fn sqlstate(err: &StoreError) -> Option<String> {
    match err {
        StoreError::Db(err) => err
            .as_database_error()
            .and_then(|err| err.code().map(|code| code.into_owned())),
        _ => None,
    }
}

/// A stake row needs the row of its validator and a stake above 0. The schema refuses a snapshot
/// that breaks either, and the stored snapshot stays.
#[tokio::test]
async fn a_stake_without_its_validator_or_of_0_is_refused() {
    let (store, _) = support::migrated().await;
    let old = validators(9_490_000, vec![row(1, 10)], vec![subnet(1, 1, 100)]);
    replace(&store, &old).await.unwrap();
    let orphan = validators(
        9_490_100,
        vec![row(1, 10)],
        vec![subnet(1, 1, 100), subnet(9, 1, 5)],
    );
    let zero = validators(9_490_100, vec![row(1, 10)], vec![subnet(1, 1, 0)]);

    let orphan = replace(&store, &orphan).await.unwrap_err();
    let zero = replace(&store, &zero).await.unwrap_err();

    assert_eq!(sqlstate(&orphan).as_deref(), Some("23503"), "{orphan:?}");
    assert_eq!(sqlstate(&zero).as_deref(), Some("23514"), "{zero:?}");
    assert_eq!(
        stored(&store).await,
        (vec![BlockNumber::new(9_490_000)], old.snapshot)
    );
}

#[tokio::test]
async fn an_empty_snapshot_empties_both_tables() {
    let (store, _) = support::migrated().await;
    replace(&store, &edges()).await.unwrap();

    replace(&store, &validators(9_490_100, vec![], vec![]))
        .await
        .unwrap();

    assert_eq!(
        stored(&store).await,
        (
            vec![],
            ValidatorSnapshot {
                rows: vec![],
                subnets: vec![]
            }
        )
    );
}

#[tokio::test]
async fn a_value_beyond_its_column_is_an_overflow_that_names_the_column() {
    type Setter = fn(&mut Validators) -> i128;
    let cases: [(&str, Setter); 3] = [
        ("validator_subnet.alpha_stake", |v| {
            v.snapshot.subnets[1].alpha_stake = Alpha::new(u64::MAX);
            i128::from(u64::MAX)
        }),
        ("validator.nominators", |v| {
            v.snapshot.rows[1].nominators = u32::MAX;
            i128::from(u32::MAX)
        }),
        ("validator.active_subnets", |v| {
            v.snapshot.rows[2].active_subnets = u32::try_from(i32::MAX).unwrap() + 1;
            i128::from(i32::MAX) + 1
        }),
    ];
    let (store, _) = support::migrated().await;
    let old = validators(9_490_000, vec![row(9, 1)], vec![subnet(9, 1, 1)]);
    replace(&store, &old).await.unwrap();

    for (column, set) in cases {
        let mut bad = edges();
        let too_big = set(&mut bad);

        let err = replace(&store, &bad).await.unwrap_err();

        assert!(
            matches!(err, StoreError::Overflow { column: c, value } if c == column && value == too_big),
            "{column}: {err:?}"
        );
        assert_eq!(
            stored(&store).await,
            (vec![BlockNumber::new(9_490_000)], old.snapshot.clone()),
            "{column}"
        );
    }
}

#[tokio::test]
async fn a_stored_stake_beyond_u128_is_an_overflow_on_the_way_out() {
    let (store, url) = support::migrated().await;
    let mut conn = PgConnection::connect(&url).await.unwrap();
    sqlx::query(
        "INSERT INTO validator (hotkey, take, weighted_stake, nominators, \
             active_subnets, updated_block, rank) \
         VALUES ($1, 0, 10::numeric ^ 39 - 1, 0, 0, 9490000, 1)",
    )
    .bind(vec![1_u8; 32])
    .execute(&mut conn)
    .await
    .unwrap();

    let err = store.validators().await.unwrap_err();

    assert!(
        matches!(
            err,
            StoreError::Overflow {
                column: "validator.weighted_stake",
                value: i128::MAX
            }
        ),
        "{err:?}"
    );
}
