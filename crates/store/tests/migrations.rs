#![allow(clippy::unwrap_used)]
//! What each migration does to the schema and to the rows a database already held.

mod support;

use bt_domain::{BlockNumber, NetUid, RaoSum, Take};
use bt_store::{Page, PoolSettings, Store, refresh_stake_yields};
use sqlx::{Connection, PgConnection};
use support::{applied_from, migrate_through};

#[tokio::test]
async fn migration_0008_gives_a_job_that_committed_before_it_the_time_of_its_earliest_row() {
    let url = support::empty().await;
    migrate_through(&url, 7).await;
    for sql in [
        "INSERT INTO checkpoint \
             (worker, mode, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
         VALUES ('prices', 'live', 100, 200, to_timestamp(2400), 200, 1), \
                ('epochs', 'live', 100, 200, to_timestamp(2400), 200, 1), \
                ('baskets', 'backfill', 500, 499, to_timestamp(0), 499, 0), \
                ('validators', 'live', 100, 200, to_timestamp(2400), 200, 1)",
        "INSERT INTO subnet_price \
             (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, lifetime_volume) \
         VALUES (to_timestamp(1200), 100, 1, 1, 1, 1, 1, 1), \
                (to_timestamp(1212), 101, 1, 1, 1, 1, 1, 1)",
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         VALUES (to_timestamp(600), 50, 1, decode(repeat('01', 32), 'hex'), 1, 1), \
                (to_timestamp(1236), 103, 1, decode(repeat('01', 32), 'hex'), 1, 1), \
                (to_timestamp(1800), 150, 1, decode(repeat('01', 32), 'hex'), 1, 1)",
        "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
         VALUES (to_timestamp(6000), 500, decode(repeat('01', 32), 'hex'), 0, 1, 1)",
    ] {
        support::execute_at(&url, sql).await.unwrap();
    }

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(report.applied, applied_from(8));
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let starts: Vec<(String, Option<i64>)> = store
        .checkpoints()
        .await
        .unwrap()
        .into_iter()
        .map(|cp| (cp.worker, cp.start_block_ts.map(|ts| ts.0.timestamp())))
        .collect();
    let start = |worker: &str, secs: Option<i64>| (worker.to_owned(), secs);
    assert_eq!(
        starts,
        [
            start("baskets", None),
            start("epochs", Some(1236)),
            start("prices", Some(1200)),
            start("validators", None),
        ]
    );
}

#[tokio::test]
async fn migrate_creates_the_pipeline_tables() {
    let url = support::empty().await;
    Store::migrate(&url).await.unwrap();

    let mut conn = PgConnection::connect(&url).await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name IN ('runtime_version', 'checkpoint', 'chain_head') \
         ORDER BY 1",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();

    assert_eq!(tables, ["chain_head", "checkpoint", "runtime_version"]);
}

#[tokio::test]
async fn migrate_makes_the_windowed_tables_hypertables() {
    let url = support::empty().await;
    Store::migrate(&url).await.unwrap();

    let mut conn = PgConnection::connect(&url).await.unwrap();
    let hypertables: Vec<String> = sqlx::query_scalar(
        "SELECT hypertable_name::text FROM timescaledb_information.hypertables ORDER BY 1",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();

    assert_eq!(
        hypertables,
        [
            "basket_snapshot",
            "epoch_dividend",
            "subnet_epoch",
            "subnet_price"
        ]
    );
}

#[tokio::test]
async fn migrate_gives_the_31_day_tables_7_day_chunks_and_a_33_day_retention() {
    let url = support::empty().await;
    Store::migrate(&url).await.unwrap();

    let mut conn = PgConnection::connect(&url).await.unwrap();
    for table in ["epoch_dividend", "subnet_epoch", "basket_snapshot"] {
        let chunk: String = sqlx::query_scalar(
            "SELECT time_interval::text FROM timescaledb_information.dimensions \
             WHERE hypertable_name = $1",
        )
        .bind(table)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        let drop_after: Vec<String> = sqlx::query_scalar(
            "SELECT config->>'drop_after' FROM timescaledb_information.jobs \
             WHERE proc_name = 'policy_retention' AND hypertable_name = $1",
        )
        .bind(table)
        .fetch_all(&mut conn)
        .await
        .unwrap();

        assert_eq!(chunk, "7 days", "{table}");
        assert_eq!(drop_after, ["33 days"], "{table}");
    }
}

#[test]
fn the_test_images_are_the_compose_image() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/test-db.sh");
    let printed = std::process::Command::new("bash")
        .args([script, "image"])
        .output()
        .unwrap();

    assert!(printed.status.success(), "{printed:?}");
    assert_eq!(
        String::from_utf8(printed.stdout).unwrap(),
        format!("{}\n", support::image())
    );
    assert!(
        support::image().contains("@sha256:"),
        "the image is pinned by its digest: {}",
        support::image()
    );
}

#[tokio::test]
async fn migration_0009_keeps_the_stored_metadata_and_lets_a_row_hold_none() {
    let url = support::empty().await;
    migrate_through(&url, 8).await;
    let with_metadata = "INSERT INTO runtime_version (spec_version, first_block, metadata) \
                         VALUES (490, 9478217, 'meta'::bytea)";
    let without_metadata =
        "INSERT INTO runtime_version (spec_version, first_block) VALUES (491, 9520960)";
    support::execute_at(&url, with_metadata).await.unwrap();
    let refused_before = support::execute_at(&url, without_metadata).await;

    let report = Store::migrate(&url).await.unwrap();
    support::execute_at(&url, without_metadata).await.unwrap();

    assert!(refused_before.is_err(), "{refused_before:?}");
    assert_eq!(report.applied, applied_from(9));
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let specs: Vec<(u32, u32)> = store
        .specs()
        .await
        .unwrap()
        .into_iter()
        .map(|(first_block, spec)| (spec.get(), first_block.get()))
        .collect();
    assert_eq!(specs, [(490, 9_478_217), (491, 9_520_960)]);
    let with_metadata: Vec<(u32, Vec<u8>)> = store
        .runtimes()
        .await
        .unwrap()
        .into_iter()
        .map(|rt| (rt.spec.get(), rt.metadata))
        .collect();
    assert_eq!(with_metadata, [(490, b"meta".to_vec())]);
}

#[tokio::test]
async fn migration_0010_leaves_a_stored_row_without_a_start_setting_and_no_job_disabled() {
    let url = support::empty().await;
    migrate_through(&url, 9).await;
    let row = "INSERT INTO checkpoint \
                   (worker, mode, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
               VALUES ('prices', 'live', 100, 200, to_timestamp(2400), 200, 1)";
    support::execute_at(&url, row).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(report.applied, applied_from(10));
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let cp = store.checkpoint("prices").await.unwrap();
    assert_eq!(cp.start, None);
    assert_eq!(cp.last_block, BlockNumber::new(200));
    assert_eq!(store.disabled_jobs().await.unwrap(), []);
}

#[tokio::test]
async fn migration_0011_gives_every_epoch_that_paid_a_hotkey_one_row() {
    let url = support::empty().await;
    migrate_through(&url, 10).await;
    support::execute_at(
        &url,
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         VALUES (to_timestamp(1200), 100, 1, decode(repeat('01', 32), 'hex'), 1, 1), \
                (to_timestamp(1200), 100, 1, decode(repeat('02', 32), 'hex'), 1, 1), \
                (to_timestamp(1200), 100, 2, decode(repeat('01', 32), 'hex'), 1, 1), \
                (to_timestamp(5532), 461, 1, decode(repeat('02', 32), 'hex'), 1, 1)",
    )
    .await
    .unwrap();

    Store::migrate(&url).await.unwrap();

    let mut conn = PgConnection::connect(&url).await.unwrap();
    let epochs: Vec<(i32, i32, i64)> = sqlx::query_as(
        "SELECT netuid, block_number, extract(epoch FROM ts)::bigint FROM subnet_epoch \
         ORDER BY netuid, block_number",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert_eq!(epochs, [(1, 100, 1200), (1, 461, 5532), (2, 100, 1200)]);
}

#[tokio::test]
async fn the_first_commit_after_migration_0012_sums_the_epochs_a_database_already_held() {
    let url = support::empty().await;
    migrate_through(&url, 10).await;
    for sql in [
        "INSERT INTO checkpoint \
             (worker, mode, start_block, start_block_ts, last_block, last_block_ts, \
              target_block, blocks_per_sec) \
         VALUES ('epochs', 'live', 100, to_timestamp(1200), 72100, to_timestamp(865200), 72100, 0)",
        "INSERT INTO subnet (netuid, registered_block, seen_block, seen_ts) \
         VALUES (1, 50, 100, to_timestamp(1200))",
        "INSERT INTO validator \
             (hotkey, take, global_weighted_stake, global_nominators, active_subnets, \
              snapshot_block) \
         VALUES (decode(repeat('01', 32), 'hex'), 0, 1000, 0, 0, 1), \
                (decode(repeat('02', 32), 'hex'), 0, 1000, 0, 0, 1)",
        "INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, snapshot_block) \
         VALUES (decode(repeat('01', 32), 'hex'), 1, 1000, 1), \
                (decode(repeat('02', 32), 'hex'), 1, 1000, 1)",
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         SELECT to_timestamp(12 * b), b, 1, decode(repeat('01', 32), 'hex'), 1, 1000 \
         FROM generate_series(200, 1300, 100) AS b",
    ] {
        support::execute_at(&url, sql).await.unwrap();
    }

    Store::migrate(&url).await.unwrap();
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let before = store
        .subnet_stakes(NetUid::new(1), Page::first(1_000))
        .await
        .unwrap();
    let mut tx = store.begin().await.unwrap();
    refresh_stake_yields(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let after = store
        .subnet_stakes(NetUid::new(1), Page::first(1_000))
        .await
        .unwrap();

    let windows = |stakes: &[bt_store::Stake]| -> Vec<(u64, Option<u64>, u64)> {
        stakes
            .iter()
            .map(|stake| {
                let window = stake.epochs.unwrap();
                let earning = window.earned.map(|earned| earned.epochs.get());
                (window.subnet_epochs, earning, window.window_secs)
            })
            .collect()
    };
    assert_eq!(windows(&before), [(0, None, 864_000), (0, None, 864_000)]);
    assert_eq!(
        windows(&after),
        [(12, Some(12), 864_000), (12, None, 864_000)]
    );
    let log_growth = after[0].epochs.unwrap().earned.unwrap().log_growth;
    assert!(
        (log_growth - 12.0 * 1.001_f64.ln()).abs() < 1e-15,
        "{log_growth}"
    );
    let mut conn = PgConnection::connect(&url).await.unwrap();
    let dividend_indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE tablename = 'epoch_dividend' ORDER BY 1",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert_eq!(dividend_indexes, ["epoch_dividend_pkey"]);
}

#[tokio::test]
async fn migration_0013_ranks_the_validators_a_database_already_held() {
    let url = support::empty().await;
    migrate_through(&url, 12).await;
    let rows = "INSERT INTO validator \
                    (hotkey, take, global_weighted_stake, global_nominators, active_subnets, \
                     snapshot_block) \
                SELECT decode(repeat(to_hex(i), 64), 'hex'), 0, stake, 0, 0, 1 \
                FROM (VALUES (5, 7), (9, 7), (1, 0), (4, 8), (3, 7)) AS v(i, stake)";
    support::execute_at(&url, rows).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(report.applied, applied_from(13));
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let listed = store
        .staked_validators(Page::first(10), RaoSum::new(0))
        .await
        .unwrap();
    let ranked: Vec<(u8, Option<u32>)> = listed
        .iter()
        .map(|validator| (validator.row.hotkey.bytes()[0], validator.rank))
        .collect();
    assert_eq!(
        ranked,
        [
            (0x44, Some(1)),
            (0x33, Some(2)),
            (0x55, Some(3)),
            (0x99, Some(4))
        ]
    );
    let unranked = store.validator(bt_domain::Hotkey::new([0x11; 32])).await;
    assert_eq!(unranked.unwrap().unwrap().rank, None);
}

#[tokio::test]
async fn migration_0014_keeps_the_snapshots_and_one_row_for_a_hotkey_at_a_time() {
    let url = support::empty().await;
    migrate_through(&url, 13).await;
    let snapshot = "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
                    VALUES (to_timestamp(6000), 500, decode(repeat('01', 32), 'hex'), 7, 1, 1), \
                           (to_timestamp(12000), 1000, decode(repeat('01', 32), 'hex'), 8, 1, 1)";
    support::execute_at(&url, snapshot).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(report.applied, applied_from(14));
    let again = "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
                 VALUES (to_timestamp(6000), 500, decode(repeat('01', 32), 'hex'), 9, 1, 1)";
    let refused = support::execute_at(&url, again).await;
    let kept = format!("{again} ON CONFLICT (hotkey, ts) DO NOTHING");
    support::execute_at(&url, &kept).await.unwrap();
    let mut conn = PgConnection::connect(&url).await.unwrap();
    let rates: Vec<String> =
        sqlx::query_scalar("SELECT rate_bits::text FROM basket_snapshot ORDER BY ts")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    let code = refused
        .unwrap_err()
        .as_database_error()
        .and_then(|error| error.code().map(|code| code.into_owned()));
    assert_eq!(code.as_deref(), Some("23505"));
    assert_eq!(rates, ["7", "8"]);
}

#[tokio::test]
async fn migration_0016_turns_the_placeholders_of_a_row_into_null() {
    let url = support::empty().await;
    migrate_through(&url, 15).await;
    let rows = "INSERT INTO checkpoint \
                    (worker, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
                VALUES ('prices', 100, 200, to_timestamp(2400), 205, 1), \
                       ('epochs', 100, 150, to_timestamp(0), 205, 1), \
                       ('baskets', 500, 499, to_timestamp(0), 499, 0)";
    support::execute_at(&url, rows).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(report.applied, applied_from(16));
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let rows: Vec<_> = store
        .checkpoints()
        .await
        .unwrap()
        .into_iter()
        .map(|cp| {
            let ts = cp.last_block_ts.map(|ts| ts.0.timestamp());
            (
                cp.worker.clone(),
                cp.committed().map(BlockNumber::get),
                ts,
                cp.target_block.map(BlockNumber::get),
            )
        })
        .collect();
    let row = |worker: &str, committed, ts, target| (worker.to_owned(), committed, ts, target);
    assert_eq!(
        rows,
        [
            row("baskets", None, None, None),
            row("epochs", Some(150), None, Some(205)),
            row("prices", Some(200), Some(2400), Some(205)),
        ]
    );
}

#[tokio::test]
async fn migration_0018_keeps_the_figures_a_database_already_held() {
    let url = support::empty().await;
    migrate_through(&url, 17).await;
    let row = "INSERT INTO validator \
                   (hotkey, take, global_weighted_stake, global_nominators, active_subnets, \
                    updated_block, rank) \
               VALUES (decode(repeat('07', 32), 'hex'), 11796, 123456789012345678901234, 42, 3, \
                       1, 1)";
    support::execute_at(&url, row).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(report.applied, applied_from(18));
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let held = store
        .validator(bt_domain::Hotkey::new([7; 32]))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            held.row.take,
            held.row.weighted_stake,
            held.row.nominators,
            held.row.active_subnets,
            held.rank
        ),
        (
            Take::new(11_796),
            RaoSum::new(123_456_789_012_345_678_901_234),
            42,
            3,
            Some(1)
        )
    );
}

#[tokio::test]
async fn migration_0019_deletes_the_stakes_its_constraints_refuse() {
    let url = support::empty().await;
    migrate_through(&url, 18).await;
    let rows = "INSERT INTO validator \
                    (hotkey, take, weighted_stake, nominators, active_subnets, updated_block, rank) \
                VALUES (decode(repeat('11', 32), 'hex'), 0, 5, 0, 0, 1, 1), \
                       (decode(repeat('22', 32), 'hex'), 0, 0, 0, 0, 1, NULL); \
                INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, updated_block) \
                VALUES (decode(repeat('11', 32), 'hex'), 1, 5, 1), \
                       (decode(repeat('11', 32), 'hex'), 2, 0, 1), \
                       (decode(repeat('22', 32), 'hex'), 0, 3, 1), \
                       (decode(repeat('33', 32), 'hex'), 1, 7, 1)";
    let mut conn = PgConnection::connect(&url).await.unwrap();
    sqlx::raw_sql(rows).execute(&mut conn).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(report.applied, applied_from(19));
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let kept: Vec<(u8, u16, u64)> = store
        .validator_subnets()
        .await
        .unwrap()
        .into_iter()
        .map(|(_, s)| (s.hotkey.bytes()[0], s.netuid.get(), s.alpha_stake.get()))
        .collect();
    assert_eq!(kept, [(0x11, 1, 5), (0x22, 0, 3)]);
}
