#![allow(clippy::unwrap_used)]
//! A job's mode: the settings each stage takes from it, the gauges that show it, the line that
//! logs a switch, and the rate a backfill's ETA comes from. The mode is derived from the last
//! block and the head, and no row stores it.

use bt_test_support::ingest as support;

use bt_chain::{Chain, FixtureSource, RetryPolicy};
use bt_domain::{BlockNumber, BlockState, Keeps, Mode, Schedule, Start, progress};
use bt_ingest::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, JobModes, ModeSettings, ReadPlan, RunnerDeps,
    Supervisor,
};
use bt_store::Store;
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use support::{Events, Recorder, WORKER, blocks, recorded, within};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const CAPACITY: NonZeroUsize = NonZeroUsize::new(4).unwrap();
const HOUR: Duration = Duration::from_secs(3600);
const EVERY_100: Schedule = Schedule::Every(NonZeroU32::new(100).unwrap());

const MODES: JobModes = JobModes {
    backfill: ModeSettings {
        concurrency: NonZeroUsize::new(4).unwrap(),
        batch: BatchSettings {
            blocks: NonZeroUsize::new(10).unwrap(),
            max_wait: HOUR,
        },
    },
    live: ModeSettings::LIVE,
};

fn chain(numbers: RangeInclusive<u32>) -> Arc<Chain<FixtureSource>> {
    Arc::new(support::chain(FixtureSource::synthetic(blocks(numbers))))
}

fn follow(
    job: Recorder,
    chain: Arc<Chain<FixtureSource>>,
    store: &Store,
    head: watch::Receiver<Option<BlockState>>,
    plan: ReadPlan,
    modes: JobModes,
) -> Supervisor {
    let mut supervisor = Supervisor::new(CancellationToken::new());
    let deps = RunnerDeps {
        chain,
        store: store.clone(),
        head,
    };
    supervisor.spawn_job(job, deps, plan, modes, CAPACITY, RetryPolicy::default());
    supervisor
}

fn mode_gauges(snapshotter: &Snapshotter) -> [Option<f64>; 2] {
    let metrics = snapshotter.snapshot().into_vec();
    [Mode::Backfill, Mode::Live].map(|mode| {
        let labels = [("worker", WORKER), ("mode", mode.as_str())];
        match recorded(&metrics, "bt_worker_mode", &labels) {
            Some(DebugValue::Gauge(value)) => Some(value.0),
            _ => None,
        }
    })
}

/// A job that follows the head at block 105, until the head jumps to 250. It reads through 250.
async fn run_a_live_job_that_fell_behind(store: &Store) -> Vec<usize> {
    let job = Recorder::new(Schedule::EveryBlock);
    let mut batches = job.batches.subscribe();
    let plan = ReadPlan {
        from: support::checkpoint_at(store, BlockNumber::new(101)).await,
        until: Some(BlockNumber::new(250)),
    };
    let (heads, head) = watch::channel(support::head(105));

    let supervisor = follow(job, chain(101..=250), store, head, plan, MODES);
    within(batches.wait_for(|batches| batches.len() == 5))
        .await
        .unwrap();
    heads.send_replace(support::head(250));
    within(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT))
        .await
        .unwrap();

    batches.borrow().clone()
}

#[tokio::test]
async fn a_job_that_starts_behind_backfills_in_batches_then_switches_to_live_once() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let (events, _recording) = Events::record();
    let store = support::test_db().await;
    let job = Recorder::new(Schedule::EveryBlock);
    let batches = job.batches.subscribe();
    let head = BlockNumber::new(4_920_449);
    let from = support::open(&store, &job, Start::Full, head.get()).await;
    let created = from.clone();
    let plan = ReadPlan {
        from,
        until: Some(head),
    };
    let (_heads, heads) = watch::channel(support::head(head.get()));

    let supervisor = follow(
        job,
        chain(4_920_350..=4_920_449),
        &store,
        heads,
        plan,
        MODES,
    );
    within(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT))
        .await
        .unwrap();

    assert_eq!(created.start_block, BlockNumber::new(4_920_350));
    let five_backfill_batches_then_each_block_alone = [vec![10; 5], vec![1; 50]].concat();
    assert_eq!(
        *batches.borrow(),
        five_backfill_batches_then_each_block_alone
    );
    let cp = store.checkpoint(WORKER).await.unwrap();
    let p = progress(&cp, Schedule::EveryBlock, head);
    assert_eq!((p.mode, cp.last_block), (Mode::Live, head));
    assert_eq!(mode_gauges(&snapshotter), [Some(0.0), Some(1.0)]);
    assert_eq!(
        events.with("message=switched mode"),
        ["message=switched mode worker=test was=backfill mode=live block=4920399 "]
    );
}

#[tokio::test]
async fn a_live_job_that_fell_behind_switches_back_to_backfill() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let (events, _recording) = Events::record();
    let store = support::test_db().await;

    let batches = run_a_live_job_that_fell_behind(&store).await;

    let live_then_one_more_then_backfill_then_live =
        [vec![1; 6], vec![10; 10], vec![1; 44]].concat();
    assert_eq!(batches, live_then_one_more_then_backfill_then_live);
    assert_eq!(mode_gauges(&snapshotter), [Some(0.0), Some(1.0)]);
    assert_eq!(
        events.with("message=switched mode"),
        [
            "message=switched mode worker=test was=live mode=backfill block=106 ",
            "message=switched mode worker=test was=backfill mode=live block=206 ",
        ]
    );
}

#[tokio::test]
async fn a_backfill_commit_stores_a_rate_that_gives_an_eta() {
    let store = support::test_db().await;

    run_a_live_job_that_fell_behind(&store).await;

    let cp = store.checkpoint(WORKER).await.unwrap();
    assert!(cp.blocks_per_sec > 0.0, "{}", cp.blocks_per_sec);
    let p = progress(&cp, Schedule::EveryBlock, BlockNumber::new(350));
    let lag_over_rate = 100.0 / f64::from(cp.blocks_per_sec);
    assert_eq!((p.mode, p.lag), (Mode::Backfill, 100));
    let eta = p.eta.unwrap().as_secs_f64();
    assert!((eta - lag_over_rate).abs() < 1e-6, "{eta} {lag_over_rate}");
}

#[tokio::test]
async fn a_job_every_100_blocks_stays_live_across_a_new_scheduled_block() {
    let (events, _recording) = Events::record();
    let store = support::test_db().await;
    let job = Recorder {
        keeps: Keeps::Snapshot,
        ..Recorder::new(EVERY_100)
    };
    let reads = job.reads.subscribe();
    let mut batches = job.batches.subscribe();
    let plan = ReadPlan {
        from: support::checkpoint_at(&store, BlockNumber::new(300)).await,
        until: Some(BlockNumber::new(430)),
    };
    let (heads, head) = watch::channel(support::head(345));

    let supervisor = follow(job, chain(300..=430), &store, head, plan, MODES);
    within(batches.wait_for(|batches| batches.len() == 1))
        .await
        .unwrap();
    heads.send_replace(support::head(430));
    within(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT))
        .await
        .unwrap();

    assert_eq!(*reads.borrow(), [300, 400]);
    assert_eq!(*batches.borrow(), [1, 1]);
    let cp = store.checkpoint(WORKER).await.unwrap();
    let p = progress(&cp, EVERY_100, BlockNumber::new(430));
    assert_eq!((p.mode, cp.last_block), (Mode::Live, BlockNumber::new(400)));
    assert_eq!(events.with("message=switched mode"), [""; 0]);
}

#[tokio::test]
async fn each_range_is_read_with_the_concurrency_of_its_mode() {
    let two_behind_five_live = JobModes {
        backfill: ModeSettings {
            concurrency: NonZeroUsize::new(2).unwrap(),
            ..MODES.backfill
        },
        live: ModeSettings {
            concurrency: NonZeroUsize::new(5).unwrap(),
            ..MODES.live
        },
    };
    let store = support::test_db().await;
    let job = Recorder::new(Schedule::EveryBlock);
    let mut reads = job.reads.subscribe();
    let latency = Duration::from_millis(2)..=Duration::from_millis(5);
    let source = FixtureSource::synthetic(blocks(101..=170)).with_latency(latency);
    let chain = Arc::new(support::chain(source));
    let plan = ReadPlan {
        from: support::checkpoint_at(&store, BlockNumber::new(101)).await,
        until: Some(BlockNumber::new(170)),
    };
    let (heads, head) = watch::channel(support::head(160));

    let supervisor = follow(
        job,
        Arc::clone(&chain),
        &store,
        head,
        plan,
        two_behind_five_live,
    );
    within(reads.wait_for(|reads| reads.len() == 60))
        .await
        .unwrap();
    let while_behind = chain.source().max_in_flight();
    heads.send_replace(support::head(170));
    within(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT))
        .await
        .unwrap();

    assert_eq!(while_behind, 2);
    assert_eq!(chain.source().max_in_flight(), 5);
}
