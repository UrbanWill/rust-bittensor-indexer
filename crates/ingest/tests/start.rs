#![allow(clippy::unwrap_used)]
//! Where a job starts on its first run, what a later run does with a changed start setting, and
//! which blocks a snapshot job reads.
mod support;

use bt_chain::{Chain, FixtureSource, RetryPolicy};
use bt_domain::{BlockNumber, Checkpoint, Keeps, Schedule, Start, Timestamp};
use bt_ingest::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, Job, PricesJob, ReadPlan, RunnerDeps, StartError,
    Supervisor, open_checkpoint, run_range,
};
use bt_store::Store;
use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use support::{Events, Recorder, WORKER, blocks, within};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const MEASURED_HEAD: u32 = 9_490_862;
const EVERY_100: Schedule = Schedule::Every(NonZeroU32::new(100).unwrap());

fn chain(numbers: RangeInclusive<u32>) -> Chain<FixtureSource> {
    support::chain(FixtureSource::synthetic(blocks(numbers)))
}

fn every_block() -> Recorder {
    Recorder::new(Schedule::EveryBlock)
}

fn snapshot_every_100() -> Recorder {
    Recorder {
        keeps: Keeps::Snapshot,
        ..Recorder::new(EVERY_100)
    }
}

fn block(n: u32) -> BlockNumber {
    BlockNumber::new(n)
}

/// Opens `job`'s checkpoint at block `head` of a chain with a block every 12 s.
async fn open<J: Job>(
    store: &Store,
    job: &J,
    start: Start,
    head: u32,
    spec_floor: Option<u32>,
) -> Result<Checkpoint, StartError> {
    let at = support::block_ref(head);
    let floor = spec_floor.map(block);
    open_checkpoint(store, &support::timed_chain(head), job, start, at, floor).await
}

#[tokio::test]
async fn a_fresh_job_at_head_starts_at_the_head_and_a_later_run_does_not_move_the_start() {
    let store = support::test_db().await;
    let job = every_block();

    let first = open(&store, &job, Start::Head, MEASURED_HEAD, None).await;
    let a_day_later = open(&store, &job, Start::Head, MEASURED_HEAD + 7_200, None).await;

    let first = first.unwrap();
    assert_eq!(first.start, Some(Start::Head));
    assert_eq!(first.start_block, block(MEASURED_HEAD));
    assert_eq!(first.start_block_ts, None);
    assert_eq!(first.last_block, block(MEASURED_HEAD - 1));
    assert_eq!(first.target_block, block(MEASURED_HEAD - 1));
    assert_eq!(first.last_block_ts, Timestamp(Default::default()));
    assert_eq!(first.blocks_per_sec, 0.0);
    assert_eq!(a_day_later.unwrap(), first);
    assert_eq!(store.checkpoint(WORKER).await.unwrap(), first);
}

#[tokio::test]
async fn a_fresh_job_every_100_blocks_at_head_starts_at_the_newest_block_it_schedules() {
    let store = support::test_db().await;

    let cp = open(
        &store,
        &snapshot_every_100(),
        Start::Head,
        MEASURED_HEAD,
        None,
    )
    .await;

    assert_eq!(cp.unwrap().start_block, block(9_490_800));
}

#[tokio::test]
async fn a_window_starts_at_the_first_block_whose_time_is_inside_it() {
    let store = support::test_db().await;
    let two_days = Start::Window(DAY * 2);

    let cp = open(&store, &every_block(), two_days, MEASURED_HEAD, None).await;

    let cp = cp.unwrap();
    assert_eq!(cp.start, Some(two_days));
    assert_eq!(cp.start_block, block(MEASURED_HEAD - 14_400));
    let window_start = support::block_ts(block(MEASURED_HEAD)).0 - DAY * 2;
    assert_eq!(support::block_ts(cp.start_block).0, window_start);
}

#[tokio::test]
async fn a_window_of_a_scheduled_job_starts_at_the_first_block_it_schedules_inside_it() {
    let store = support::test_db().await;
    let job = Recorder::new(EVERY_100);

    let cp = open(&store, &job, Start::Window(DAY * 31), MEASURED_HEAD, None).await;

    assert_eq!(MEASURED_HEAD - 31 * 7_200, 9_267_662);
    assert_eq!(cp.unwrap().start_block, block(9_267_700));
}

#[tokio::test]
async fn a_spec_floor_above_the_window_is_where_the_job_starts() {
    let store = support::test_db().await;
    let floor = 9_480_000;

    let cp = open(
        &store,
        &every_block(),
        Start::Window(DAY * 2),
        MEASURED_HEAD,
        Some(floor),
    )
    .await;

    assert_eq!(cp.unwrap().start_block, block(floor));
}

#[tokio::test]
async fn full_starts_at_the_first_block_the_job_can_read() {
    let from_dtao = support::test_db().await;
    let from_a_spec = support::test_db().await;
    let job = Recorder::new(EVERY_100);

    let dtao = open(&from_dtao, &job, Start::Full, MEASURED_HEAD, None).await;
    let spec = open(
        &from_a_spec,
        &job,
        Start::Full,
        MEASURED_HEAD,
        Some(8_765_684),
    )
    .await;

    assert_eq!(dtao.unwrap().start_block, block(4_920_400));
    assert_eq!(spec.unwrap().start_block, block(8_765_700));
}

#[tokio::test]
async fn a_block_start_is_that_block_or_the_first_scheduled_block_after_it() {
    let each = support::test_db().await;
    let scheduled = support::test_db().await;
    let at = Start::Block(block(9_400_001));

    let every = open(&each, &every_block(), at, MEASURED_HEAD, None).await;
    let every_100 = open(
        &scheduled,
        &Recorder::new(EVERY_100),
        at,
        MEASURED_HEAD,
        None,
    )
    .await;

    let every = every.unwrap();
    assert_eq!(every.start, Some(at));
    assert_eq!(every.start_block, block(9_400_001));
    assert_eq!(every_100.unwrap().start_block, block(9_400_100));
}

#[tokio::test]
async fn a_block_start_below_the_first_block_the_job_reads_is_refused() {
    let store = support::test_db().await;
    let below = Start::Block(block(8_000_000));

    let err = open(
        &store,
        &every_block(),
        below,
        MEASURED_HEAD,
        Some(8_765_684),
    )
    .await
    .unwrap_err();

    assert_eq!(
        err.to_string(),
        "jobs.test.start is `block:8000000`, and test reads no block below 8765684. Set it to \
         `full` to start there"
    );
    assert!(store.checkpoints().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_changed_start_setting_stops_the_start_and_names_both_settings() {
    let store = support::test_db().await;
    let job = every_block();
    let created = open(&store, &job, Start::Window(DAY * 31), MEASURED_HEAD, None)
        .await
        .unwrap();

    let err = open(&store, &job, Start::Head, MEASURED_HEAD + 100, None)
        .await
        .unwrap_err();

    assert_eq!(
        err.to_string(),
        "jobs.test.start is `head`, and the checkpoint of test was created with `window:31d`. \
         A start setting takes effect only when a job first runs. To keep the stored history, \
         set jobs.test.start back to `window:31d`. To start test again from `head`, stop \
         ingest and run `bt-indexer checkpoint reset test --yes`"
    );
    assert_eq!(store.checkpoint(WORKER).await.unwrap(), created);
}

#[tokio::test]
async fn the_same_window_written_in_another_unit_is_not_a_change() {
    let store = support::test_db().await;
    let job = every_block();
    let in_days: Start = "window:2d".parse().unwrap();
    let in_hours: Start = "window:48h".parse().unwrap();
    let created = open(&store, &job, in_days, MEASURED_HEAD, None).await;

    let later = open(&store, &job, in_hours, MEASURED_HEAD + 100, None).await;

    assert_eq!(later.unwrap(), created.unwrap());
}

#[tokio::test]
async fn a_row_from_before_the_setting_was_stored_takes_the_configured_one_and_logs_it() {
    let (events, _recording) = Events::record();
    let store = support::test_db().await;
    let job = every_block();
    let created = open(
        &store,
        &job,
        Start::Block(block(9_400_000)),
        MEASURED_HEAD,
        None,
    )
    .await
    .unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET start_setting = NULL")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let adopted = open(&store, &job, Start::Window(DAY * 2), MEASURED_HEAD, None).await;
    let again = open(&store, &job, Start::Window(DAY * 2), MEASURED_HEAD, None).await;

    let expected = Checkpoint {
        start: Some(Start::Window(DAY * 2)),
        ..created
    };
    assert_eq!(adopted.unwrap(), expected);
    assert_eq!(again.unwrap(), expected);
    assert_eq!(store.checkpoint(WORKER).await.unwrap(), expected);
    assert_eq!(
        events.with("took the configured one"),
        [
            "message=the checkpoint is from before start settings were stored, and took the \
          configured one. Its start block stays worker=\"test\" start=window:2d \
          start_block=9400000 "
        ]
    );
}

/// `subnet_price` keeps rows for 4 days.
#[tokio::test]
async fn a_start_that_reaches_back_further_than_the_table_keeps_rows_is_refused() {
    let store = support::test_db().await;
    let message = async |start: Start| {
        let err = open(&store, &PricesJob, start, MEASURED_HEAD, None).await;
        err.unwrap_err().to_string()
    };
    let refused = |start: &str| {
        format!(
            "jobs.prices.start is `{start}`, which starts further back than subnet_price keeps \
             rows. Its retention policy drops rows older than 4 days. Change the policy in a \
             migration first"
        )
    };
    let five_days_back = MEASURED_HEAD - 5 * 7_200;

    assert_eq!(message(Start::Full).await, refused("full"));
    assert_eq!(message(Start::Window(DAY * 5)).await, refused("window:5d"));
    assert_eq!(
        message(Start::Block(block(five_days_back))).await,
        refused(&format!("block:{five_days_back}"))
    );
    assert!(store.checkpoints().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_start_inside_what_the_table_keeps_is_taken() {
    let window = support::test_db().await;
    let at_block = support::test_db().await;
    let four_days_back = MEASURED_HEAD - 4 * 7_200;

    let windowed = open(
        &window,
        &PricesJob,
        Start::Window(DAY * 4),
        MEASURED_HEAD,
        None,
    )
    .await;
    let from_block = open(
        &at_block,
        &PricesJob,
        Start::Block(block(four_days_back)),
        MEASURED_HEAD,
        None,
    )
    .await;

    assert_eq!(windowed.unwrap().start_block, block(four_days_back));
    assert_eq!(from_block.unwrap().start_block, block(four_days_back));
}

/// A later run checks the policy again, because a row from before the setting was stored takes
/// whatever is configured.
#[tokio::test]
async fn a_stored_row_does_not_let_a_start_past_the_retention_through() {
    let store = support::test_db().await;
    open(&store, &PricesJob, Start::Head, MEASURED_HEAD, None)
        .await
        .unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET start_setting = NULL")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let err = open(&store, &PricesJob, Start::Full, MEASURED_HEAD, None).await;

    assert!(
        matches!(err, Err(StartError::PastRetention { .. })),
        "{err:?}"
    );
    assert_eq!(store.checkpoint("prices").await.unwrap().start, None);
}

const BLOCKS_A_DAY: u32 = 7_200;

/// Gives `prices` a commit at block `n`, as a run that reached it would leave the row.
async fn committed_at(store: &Store, n: u32) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "UPDATE checkpoint SET last_block = $1, last_block_ts = $2 WHERE worker = 'prices'",
    )
    .bind(i32::try_from(n).unwrap())
    .bind(support::block_ts(block(n)).0)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

/// `prices` keeps a window of 2 days in a table that keeps 4. After a stop of 10 days it goes on
/// at the first block of the window, and not at blocks whose rows retention would drop.
#[tokio::test]
async fn a_windowed_job_back_after_a_stop_longer_than_its_window_skips_to_the_window() {
    let (events, _recording) = Events::record();
    let store = support::test_db().await;
    let window = Start::Window(DAY * 2);
    open(&store, &PricesJob, window, MEASURED_HEAD, None)
        .await
        .unwrap();
    committed_at(&store, MEASURED_HEAD).await;
    let back = MEASURED_HEAD + 10 * BLOCKS_A_DAY;

    let resumed = open(&store, &PricesJob, window, back, None).await.unwrap();

    let first = back - 2 * BLOCKS_A_DAY;
    assert_eq!(resumed.start, Some(window));
    assert_eq!(resumed.start_block, block(first));
    assert_eq!(resumed.last_block, block(first - 1));
    assert_eq!(resumed.start_block_ts, None);
    assert_eq!(store.checkpoint("prices").await.unwrap(), resumed);
    assert_eq!(
        events.with("skips to the window's first block").len(),
        1,
        "{:?}",
        events.all()
    );
}

/// A start that is no window is bounded by what the table keeps, 4 days for `prices`, also
/// when the job never committed a block.
#[tokio::test]
async fn a_job_with_no_window_back_after_a_long_stop_skips_to_what_its_table_keeps() {
    let store = support::test_db().await;
    open(&store, &PricesJob, Start::Head, MEASURED_HEAD, None)
        .await
        .unwrap();
    let back = MEASURED_HEAD + 10 * BLOCKS_A_DAY;

    let resumed = open(&store, &PricesJob, Start::Head, back, None)
        .await
        .unwrap();

    assert_eq!(resumed.start_block, block(back - 4 * BLOCKS_A_DAY));
    assert_eq!(resumed.last_block, block(back - 4 * BLOCKS_A_DAY - 1));
}

/// `checkpoint set` moves a row back with no time, and the start reads the time of the next
/// block from the node instead of taking the row for one that is 56 years old.
#[tokio::test]
async fn a_row_moved_back_inside_the_window_goes_on_from_where_it_was_moved() {
    let store = support::test_db().await;
    let window = Start::Window(DAY * 2);
    let created = open(&store, &PricesJob, window, MEASURED_HEAD, None)
        .await
        .unwrap();
    committed_at(&store, MEASURED_HEAD).await;
    let gap = created.start_block.get() + 100;
    assert!(store.rewind_checkpoint("prices", block(gap)).await.unwrap());

    let resumed = open(&store, &PricesJob, window, MEASURED_HEAD + 10, None).await;

    let resumed = resumed.unwrap();
    assert_eq!(resumed.start_block, created.start_block);
    assert_eq!(resumed.last_block, block(gap));
}

#[tokio::test]
async fn a_job_back_inside_its_window_goes_on_from_its_checkpoint() {
    let store = support::test_db().await;
    let window = Start::Window(DAY * 2);
    open(&store, &PricesJob, window, MEASURED_HEAD, None)
        .await
        .unwrap();
    committed_at(&store, MEASURED_HEAD).await;
    let before = store.checkpoint("prices").await.unwrap();

    let resumed = open(
        &store,
        &PricesJob,
        window,
        MEASURED_HEAD + BLOCKS_A_DAY,
        None,
    )
    .await;

    assert_eq!(resumed.unwrap(), before);
}

#[tokio::test]
async fn a_snapshot_job_reads_only_the_newest_scheduled_block_also_after_a_long_stop() {
    let store = support::test_db().await;
    let first_run = snapshot_every_100();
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
    let second_run = snapshot_every_100();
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
async fn a_snapshot_job_that_follows_the_head_reads_each_newest_scheduled_block_once() {
    let store = support::test_db().await;
    let job = snapshot_every_100();
    let mut reads = job.reads.subscribe();
    let (heads, head) = watch::channel(support::head(9_491_345));
    let from = support::open(&store, &job, Start::Head, 9_491_345).await;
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
