#![allow(clippy::unwrap_used)]
//! The progress metrics the writer sets, read through a recorder local to each test.

use bt_test_support::ingest as support;

use bt_domain::{BlockNumber, Schedule, Start, ToF64, progress};
use bt_ingest::{BatchSettings, ToWriter, write_stage};
use chrono::{TimeZone, Utc};
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use support::{Recorder, WORKER, recorded};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn progress_gauges_match_progress_between_scheduled_blocks() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let store = support::test_db().await;
    support::checkpoint_at(&store, BlockNumber::new(100)).await;
    let schedule = Schedule::Every(NonZeroU32::new(100).unwrap());
    let job = Arc::new(Recorder::new(schedule));
    let (tx, rx) = mpsc::channel(4);
    for n in [100, 200].map(BlockNumber::new) {
        tx.send(ToWriter::Rows(n)).await.unwrap();
    }
    tx.send(ToWriter::End).await.unwrap();
    let (_heads, head) = watch::channel(support::head(250));

    write_stage(
        job,
        store.clone(),
        rx,
        head,
        support::in_every_mode(NonZeroUsize::MIN, BatchSettings::LIVE),
        support::commit_retry(),
        CancellationToken::new(),
    )
    .await
    .unwrap();

    let metrics = snapshotter.snapshot().into_vec();
    let cp = store.checkpoint(WORKER).await.unwrap();
    let p = progress(&cp, schedule, BlockNumber::new(250));
    let gauge = |name, labels: &[(&str, &str)]| match recorded(&metrics, name, labels) {
        Some(DebugValue::Gauge(value)) => Some(value.0),
        _ => None,
    };
    let worker = [("worker", WORKER)];
    assert_eq!(p.lag, 0);
    assert_eq!(gauge("bt_lag_blocks", &worker), Some(f64::from(p.lag)));
    assert_eq!(gauge("bt_checkpoint_block", &worker), Some(200.0));
    assert_eq!(gauge("bt_start_block", &worker), Some(100.0));
    assert_eq!(
        recorded(&metrics, "bt_blocks_advanced_total", &worker),
        Some(&DebugValue::Counter(101))
    );
    assert_eq!(
        recorded(&metrics, "bt_blocks_committed_total", &worker),
        Some(&DebugValue::Counter(2))
    );
    assert_eq!(
        gauge("bt_worker_mode", &[("worker", WORKER), ("mode", "live")]),
        Some(1.0)
    );
    assert_eq!(
        gauge(
            "bt_worker_mode",
            &[("worker", WORKER), ("mode", "backfill")]
        ),
        Some(0.0)
    );
    let committed = gauge("bt_last_commit_timestamp_seconds", &worker).unwrap();
    let stored = cp.updated_at.0.timestamp_micros().to_f64() / 1e6;
    let now = Utc::now().timestamp_micros().to_f64() / 1e6;
    assert!(
        (stored..=now).contains(&committed),
        "the last commit at {committed} is not between the stored {stored} and {now}"
    );
}

#[tokio::test]
async fn progress_commit_age_starts_from_the_stored_updated_at() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let store = support::test_db().await;
    store
        .create_checkpoint(
            WORKER,
            BlockNumber::new(100),
            Start::Block(BlockNumber::new(100)),
        )
        .await
        .unwrap();
    let updated_at = Utc.timestamp_opt(1_739_482_836, 0).unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET updated_at = $2 WHERE worker = $1")
        .bind(WORKER)
        .bind(updated_at)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    support::checkpoint_at(&store, BlockNumber::new(100)).await;

    let metrics = snapshotter.snapshot().into_vec();
    let worker = [("worker", WORKER)];
    assert_eq!(
        recorded(&metrics, "bt_last_commit_timestamp_seconds", &worker),
        Some(&DebugValue::Gauge(1_739_482_836.0.into()))
    );
    assert_eq!(
        recorded(&metrics, "bt_checkpoint_block", &worker),
        Some(&DebugValue::Gauge(99.0.into()))
    );
    assert_eq!(
        recorded(&metrics, "bt_lag_blocks", &worker),
        Some(&DebugValue::Gauge(1.0.into()))
    );
}
