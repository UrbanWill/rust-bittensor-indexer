#![allow(clippy::unwrap_used)]
//! The gap check of `prices`: the gauge it sets, the error it logs, the blocks it looks at, and
//! how it stops.

use bt_test_support::ingest as support;

use bt_domain::{BlockNumber, Start};
use bt_ingest::{GAP_CHECK_INTERVAL, Supervisor};
use bt_store::Store;
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use std::ops::RangeInclusive;
use std::time::Duration;
use support::{Events, recorded, within};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const FIRST: u32 = 100;
const LAST: u32 = 104;

async fn prices_through_last() -> Store {
    let store = support::test_db().await;
    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(FIRST),
            Start::Block(BlockNumber::new(FIRST)),
        )
        .await
        .unwrap();
    support::rewind(&store, "prices", BlockNumber::new(LAST)).await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO subnet_price \
         SELECT now() - make_interval(secs => 12 * ($2 - b)), b, n, 1, 1, 1, 1, 1 \
         FROM generate_series($1::integer, $2::integer) b, generate_series(1, 2) n",
    )
    .bind(i32::try_from(FIRST).unwrap())
    .bind(i32::try_from(LAST).unwrap())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    store
}

async fn insert_blocks(store: &Store, blocks: RangeInclusive<u32>) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO subnet_price \
         SELECT now() - make_interval(secs => 12 * ($2 - b)), b, n, 1, 1, 1, 1, 1 \
         FROM generate_series($1::integer, $2::integer) b, generate_series(1, 2) n",
    )
    .bind(i32::try_from(*blocks.start()).unwrap())
    .bind(i32::try_from(*blocks.end()).unwrap())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn delete_block(store: &Store, block: i32) {
    let mut tx = store.begin().await.unwrap();
    let deleted = sqlx::query("DELETE FROM subnet_price WHERE block_number = $1")
        .bind(block)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 2);
    tx.commit().await.unwrap();
}

/// A shutdown timeout no test waits out, so a check that ignores the cancel fails `within`.
const NEVER_IN_A_TEST: Duration = Duration::from_secs(3600);

fn start(store: Store, every: Duration, token: &CancellationToken) -> JoinHandle<()> {
    let mut supervisor = Supervisor::new(token.clone());
    supervisor.spawn_gap_check(store, every);
    tokio::spawn(async move {
        supervisor.run(NEVER_IN_A_TEST).await.unwrap();
    })
}

fn gap_gauge(snapshotter: &Snapshotter) -> Option<f64> {
    let metrics = snapshotter.snapshot().into_vec();
    match recorded(&metrics, "bt_gap_blocks", &[("worker", "prices")]) {
        Some(DebugValue::Gauge(value)) => Some(value.0),
        _ => None,
    }
}

async fn gauge_reaches(snapshotter: &Snapshotter, value: f64) {
    within(async {
        while gap_gauge(snapshotter) != Some(value) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn gap_check_sees_a_deleted_block() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let (events, _guard) = Events::record();
    let store = prices_through_last().await;
    delete_block(&store, 102).await;
    let token = CancellationToken::new();

    let run = start(store, GAP_CHECK_INTERVAL, &token);
    gauge_reaches(&snapshotter, 1.0).await;
    token.cancel();
    within(run).await.unwrap();

    let errors = events.with("blocks are missing below the checkpoint");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("missing=1 "), "{errors:?}");
}

/// A `checkpoint reset` keeps the rows the job stored, so rows can lie below the start block of
/// the job's new history. The blocks between them and the start block are not missing.
#[tokio::test]
async fn gap_check_counts_from_the_start_block_and_not_from_a_row_below_it() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let store = prices_through_last().await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO subnet_price VALUES (now() - INTERVAL '1 hour', 50, 1, 1, 1, 1, 1, 1)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    delete_block(&store, 102).await;
    let token = CancellationToken::new();

    let run = start(store, GAP_CHECK_INTERVAL, &token);
    gauge_reaches(&snapshotter, 1.0).await;
    token.cancel();
    within(run).await.unwrap();
}

/// A later check looks only at the blocks committed since the check before it: it finds the
/// block missing at the start of them, and does not look again below them.
#[tokio::test]
async fn gap_check_looks_again_only_at_the_blocks_committed_since_the_last_check() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let (events, _guard) = Events::record();
    let store = prices_through_last().await;
    let token = CancellationToken::new();

    let run = start(store.clone(), Duration::from_millis(20), &token);
    gauge_reaches(&snapshotter, 0.0).await;
    let errors_without_a_gap = events.with("blocks are missing").len();
    delete_block(&store, 101).await;
    insert_blocks(&store, LAST + 2..=LAST + 4).await;
    support::rewind(&store, "prices", BlockNumber::new(LAST + 4)).await;
    gauge_reaches(&snapshotter, 1.0).await;
    token.cancel();
    within(run).await.unwrap();

    assert_eq!(errors_without_a_gap, 0);
    let errors = events.with("blocks are missing below the checkpoint");
    assert_eq!(errors.len(), 1, "{errors:?}");
    let first = LAST + 1;
    assert!(
        errors[0].contains(&format!("missing=1 first_missing={first} ")),
        "{errors:?}"
    );
    assert!(
        errors[0].contains(&format!("checkpoint set prices {LAST} --yes")),
        "{errors:?}"
    );
}

/// A job that stopped past its retention skips ahead at its next start, which moves its
/// `start_block` past the blocks the last check looked at. The blocks it skipped are not part
/// of its history, so the next check counts only the block missing after the new start.
#[tokio::test]
async fn gap_check_counts_nothing_that_a_skip_past_the_last_check_left_out() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let (events, _guard) = Events::record();
    let store = prices_through_last().await;
    let token = CancellationToken::new();
    let skipped_to = LAST + 100;

    let run = start(store.clone(), Duration::from_millis(20), &token);
    gauge_reaches(&snapshotter, 0.0).await;
    assert!(
        store
            .skip_to("prices", BlockNumber::new(skipped_to))
            .await
            .unwrap()
    );
    insert_blocks(&store, skipped_to..=skipped_to + 3).await;
    delete_block(&store, i32::try_from(skipped_to + 1).unwrap()).await;
    support::rewind(&store, "prices", BlockNumber::new(skipped_to + 3)).await;
    gauge_reaches(&snapshotter, 1.0).await;
    token.cancel();
    within(run).await.unwrap();

    let errors = events.with("blocks are missing below the checkpoint");
    assert_eq!(errors.len(), 1, "{errors:?}");
    let first = skipped_to + 1;
    assert!(
        errors[0].contains(&format!("missing=1 first_missing={first} ")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn gap_check_sets_0_on_an_empty_table() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let store = support::test_db().await;
    let token = CancellationToken::new();

    let run = start(store, GAP_CHECK_INTERVAL, &token);
    gauge_reaches(&snapshotter, 0.0).await;
    token.cancel();
    within(run).await.unwrap();
}
