//! The read stage over synthetic blocks: block order, the limit on reads at once, and a read
//! that panics.

mod support;

use bt_chain::FixtureSource;
use bt_domain::{BlockNumber, Schedule};
use bt_ingest::{BatchSettings, ReadPlan, RunnerError, ToWriter, read_stage, run_range};
use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use support::{Recorder, WORKER, blocks};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

const LATENCY: RangeInclusive<Duration> = Duration::from_millis(20)..=Duration::from_millis(117);

#[tokio::test(start_paused = true)]
async fn read_keeps_block_order() {
    let source = FixtureSource::synthetic(blocks(1..=200)).with_latency(LATENCY);
    let chain = Arc::new(support::chain(source));
    let job = Recorder::new(Schedule::EveryBlock);
    let ended = job.reads.subscribe();
    let (_heads, head) = watch::channel(support::head(200));
    let plan = ReadPlan {
        from: support::checkpoint_before(BlockNumber::new(1)),
        until: Some(BlockNumber::new(200)),
    };
    let eight_at_once = NonZeroUsize::new(8).unwrap();
    let (tx, mut rx) = mpsc::channel(4);
    let stage = tokio::spawn(read_stage(
        Arc::new(job),
        Arc::clone(&chain),
        head,
        plan,
        support::in_every_mode(eight_at_once, BatchSettings::LIVE),
        tx,
        CancellationToken::new(),
    ));

    let mut received = Vec::new();
    while let Some(message) = rx.recv().await {
        received.push(match message {
            ToWriter::Rows(n, stored) => Some((n.get(), stored.get())),
            ToWriter::End => None,
        });
    }
    stage.await.unwrap().unwrap();

    let each_block_in_order_then_end: Vec<_> =
        (1..=200).map(|n| Some((n, n))).chain([None]).collect();
    assert_eq!(received, each_block_in_order_then_end);
    assert!(
        !ended.borrow().is_sorted(),
        "the reads ended in block order, so nothing put the rows back in order"
    );
    assert_eq!(chain.source().max_in_flight(), 8);
    assert_eq!(chain.source().calls(), 400);
}

#[tokio::test]
async fn read_panic_is_an_error_at_its_block() {
    let store = support::test_db().await;
    let source = FixtureSource::synthetic(blocks(1..=20)).panic_at(BlockNumber::new(7));

    let err = run_range(
        Recorder::new(Schedule::EveryBlock),
        support::chain(source),
        &store,
        blocks(1..=20),
    )
    .await
    .unwrap_err();

    assert!(
        matches!(
            &err,
            RunnerError::ReadPanicked { block, source }
                if *block == BlockNumber::new(7) && source.is_panic()
        ),
        "{err:?}"
    );
    let committed = store.checkpoint(WORKER).await.unwrap().last_block;
    assert!(committed < BlockNumber::new(7), "{committed:?}");
}
