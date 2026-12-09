//! Where a job starts on its first run, and which blocks a `Latest` job reads.
mod support;

use bt_chain::{Chain, FixtureSource, RetryPolicy};
use bt_domain::{BlockNumber, History, Schedule, Timestamp};
use bt_ingest::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, ReadPlan, RunnerDeps, Supervisor, open_checkpoint,
    run_range,
};
use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use support::{Recorder, WORKER, blocks, within};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const TWO_DAYS: Duration = Duration::from_secs(2 * 24 * 60 * 60);
const MEASURED_HEAD: BlockNumber = BlockNumber::new(9_490_862);
const EVERY_100: Schedule = Schedule::Every(NonZeroU32::new(100).unwrap());

fn chain(numbers: RangeInclusive<u32>) -> Chain<FixtureSource> {
    support::chain(FixtureSource::synthetic(blocks(numbers)))
}

fn windowed() -> Recorder {
    Recorder {
        history: History::Window(TWO_DAYS),
        ..Recorder::new(Schedule::EveryBlock)
    }
}

fn latest_every_100() -> Recorder {
    Recorder {
        history: History::Latest,
        ..Recorder::new(EVERY_100)
    }
}

#[tokio::test]
async fn a_fresh_job_starts_at_its_window_and_a_later_run_does_not_move_the_start() {
    let store = support::test_db().await;
    let job = windowed();

    let first = open_checkpoint(&store, &job, MEASURED_HEAD, None)
        .await
        .unwrap();
    let a_day_later = BlockNumber::new(MEASURED_HEAD.get() + 7_200);
    let later = open_checkpoint(&store, &job, a_day_later, None)
        .await
        .unwrap();

    assert_eq!(first.start_block, BlockNumber::new(9_469_262));
    assert_eq!(first.last_block, BlockNumber::new(9_469_261));
    assert_eq!(first.target_block, BlockNumber::new(9_469_261));
    assert_eq!(first.last_block_ts, Timestamp(Default::default()));
    assert_eq!(first.blocks_per_sec, 0.0);
    assert_eq!(later, first);
    assert_eq!(store.checkpoint(WORKER).await.unwrap(), first);
}

#[tokio::test]
async fn a_spec_floor_above_the_window_is_where_the_job_starts() {
    let store = support::test_db().await;
    let floor = BlockNumber::new(9_480_000);

    let cp = open_checkpoint(&store, &windowed(), MEASURED_HEAD, Some(floor))
        .await
        .unwrap();

    assert_eq!(cp.start_block, floor);
}

#[tokio::test]
async fn a_latest_job_reads_only_the_newest_scheduled_block_also_after_a_long_stop() {
    let store = support::test_db().await;
    let first_run = latest_every_100();
    let first_reads = first_run.reads.subscribe();
    let stopped_at = 9_491_345;
    let back_at = stopped_at + 7_200;

    let until_the_stop = blocks(9_491_050..=stopped_at);
    run_range(
        first_run,
        chain(9_491_050..=stopped_at),
        &store,
        until_the_stop,
    )
    .await
    .unwrap();
    let second_run = latest_every_100();
    let second_reads = second_run.reads.subscribe();
    let only_the_newest = chain(9_498_500..=back_at);
    run_range(
        second_run,
        only_the_newest,
        &store,
        blocks(9_491_050..=back_at),
    )
    .await
    .unwrap();

    assert_eq!(*first_reads.borrow(), [9_491_300]);
    assert_eq!(*second_reads.borrow(), [9_498_500]);
    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.start_block, BlockNumber::new(9_491_050));
    assert_eq!(cp.last_block, BlockNumber::new(9_498_500));
}

#[tokio::test]
async fn a_latest_job_that_follows_the_head_reads_each_newest_scheduled_block_once() {
    let store = support::test_db().await;
    let job = latest_every_100();
    let mut reads = job.reads.subscribe();
    let (heads, head) = watch::channel(support::head(9_491_345));
    let from = open_checkpoint(&store, &job, BlockNumber::new(9_491_345), None)
        .await
        .unwrap();
    let plan = ReadPlan {
        from,
        until: Some(BlockNumber::new(9_491_612)),
    };
    let deps = RunnerDeps {
        chain: Arc::new(chain(9_491_300..=9_491_612)),
        store: store.clone(),
        head,
    };
    let mut supervisor = Supervisor::new(CancellationToken::new());
    supervisor.spawn_job(
        job,
        deps,
        plan,
        support::in_every_mode(NonZeroUsize::MIN, BatchSettings::LIVE),
        NonZeroUsize::MIN,
        RetryPolicy::default(),
    );

    within(reads.wait_for(|reads| !reads.is_empty()))
        .await
        .unwrap();
    heads.send_replace(support::head(9_491_399));
    heads.send_replace(support::head(9_491_612));
    within(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT))
        .await
        .unwrap();

    assert_eq!(*reads.borrow(), [9_491_300, 9_491_600]);
    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.start_block, BlockNumber::new(9_491_300));
    assert_eq!(cp.last_block, BlockNumber::new(9_491_600));
}
