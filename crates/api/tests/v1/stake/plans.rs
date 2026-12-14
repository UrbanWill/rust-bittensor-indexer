use super::*;
use crate::support::{one_connection, prepared_plan};
use bt_domain::NetUid;
use bt_store::Page;
use sqlx::{Connection, PgConnection};

fn reads_of<'a>(plan: &'a str, relations: &[&str]) -> Vec<&'a str> {
    plan.lines()
        .filter(|line| relations.iter().any(|relation| line.contains(relation)))
        .filter(|line| line.contains("loops="))
        .collect()
}

/// PostgreSQL plans a prepared statement for its values on the first five runs, and may keep one
/// plan for every value from the sixth.
#[tokio::test]
async fn subnet_stakes_read_what_the_subnet_shares_once_on_each_of_seven_runs() {
    let (_, url) = db::migrated().await;
    let store = Store::connect(&url, one_connection()).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    checkpoints(&mut tx).await;
    subnet(&mut tx, 1, 0).await;
    for blocks_before_tip in 0..3 {
        price(&mut tx, 1, blocks_before_tip, 2_000_000_000).await;
    }
    sqlx::query(
        "INSERT INTO validator \
             (hotkey, take, weighted_stake, nominators, active_subnets, updated_block) \
         SELECT decode(lpad(to_hex(h), 64, '0'), 'hex'), 0, 0, 0, 0, 1 \
         FROM generate_series(1, 64) h",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, updated_block) \
         SELECT decode(lpad(to_hex(h), 64, '0'), 'hex'), n, 1000 + h, 1 \
         FROM generate_series(1, 64) h, generate_series(1, 8) n",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO yield_span (netuid, epochs) VALUES (1, 12)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query("ANALYZE").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();

    let stakes = store
        .subnet_stakes(NetUid::new(1), Page::first(1_000))
        .await
        .unwrap();
    assert_eq!(stakes.len(), 64);
    assert_eq!(stakes.first().unwrap().price, Some(Rao::new(2_000_000_000)));

    let arguments = "(1, 'epochs', 9223372036854775807, '\\x', 1000)";
    for run in 1..=7 {
        let plan = prepared_plan(&store, "%FROM validator_subnet s%LIMIT $5%", arguments).await;

        let shared = reads_of(
            &plan,
            &[
                "subnet_price",
                "on checkpoint ",
                "on subnet ",
                "on yield_span ",
            ],
        );
        assert!(shared.len() >= 4, "run {run}:\n{plan}");
        for read in shared {
            assert!(read.ends_with("loops=1)"), "run {run}:\n{plan}");
        }
    }
}

#[tokio::test]
async fn root_windows_read_each_hotkey_in_the_index_of_the_primary_key_on_each_of_seven_runs() {
    let (_, url) = db::migrated().await;
    let store = Store::connect(&url, one_connection()).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    checkpoints(&mut tx).await;
    sqlx::query(
        "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
         SELECT $1 - s * INTERVAL '6 hours', 100000 - s, decode(lpad(to_hex(h), 64, '0'), 'hex'), \
                1000000 - s, 1000000, 1000000 + h \
         FROM generate_series(0, 139) s, generate_series(1, 48) h \
         ORDER BY s DESC, h",
    )
    .bind(head())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    // A vacuum marks the pages all-visible, as autovacuum does after every 1,000 rows.
    let mut session = PgConnection::connect(&url).await.unwrap();
    sqlx::query("VACUUM ANALYZE basket_snapshot")
        .execute(&mut session)
        .await
        .unwrap();
    session.close().await.unwrap();
    let hotkeys: Vec<Hotkey> = (1..=8)
        .map(|h| {
            let mut hotkey = [0; 32];
            hotkey[31] = h;
            Hotkey::new(hotkey)
        })
        .collect();
    let since = Timestamp(head() - TimeDelta::days(30));
    let anchor = store.checkpoint("baskets").await.unwrap();

    let windows = store.root_windows(&hotkeys, since, &anchor).await.unwrap();
    let snapshots: Vec<u64> = windows.values().map(|window| window.snapshots).collect();
    assert_eq!(snapshots, [120; 8]);

    let keys: Vec<String> = (1..=8)
        .map(|h| format!("'\\x{}{h:02x}'", "00".repeat(31)))
        .collect();
    let arguments = format!(
        "(ARRAY[{}]::bytea[], '{}', 100000)",
        keys.join(", "),
        since.0.to_rfc3339()
    );
    for run in 1..=7 {
        let plan = prepared_plan(&store, "%FROM basket_snapshot s%", &arguments).await;

        let chunks = reads_of(&plan, &["basket_snapshot_pkey"]);
        assert!(chunks.len() >= 4, "run {run}:\n{plan}");
        for chunk in chunks {
            assert!(chunk.contains("Index Only Scan"), "run {run}:\n{plan}");
        }
        let fetches: Vec<&str> = plan
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with("Heap Fetches"))
            .collect();
        assert!(
            fetches.iter().all(|line| *line == "Heap Fetches: 0"),
            "run {run}:\n{plan}"
        );
        assert!(!plan.contains("Sort Method"), "run {run}:\n{plan}");
    }
}
