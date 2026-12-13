//! The `checkpoint` subcommands: `show`, `reset`, and `set`.
//!
//! `reset` and `set` change a row that a running `ingest` holds in memory, so each takes the
//! ingest lock first and refuses while another session holds it.

use crate::status::{table, thousands};
use anyhow::{Context, bail};
use bt_domain::{BlockNumber, Checkpoint};
use bt_store::{IngestLock, PoolSettings, SchemaUse, Store, StoreError};

const NONE: &str = "-";
const HEADER: [&str; 6] = [
    "WORKER",
    "START",
    "START BLOCK",
    "START TIME",
    "LAST BLOCK",
    "LAST TIME",
];

/// The `application_name` of the command's sessions.
const APPLICATION_NAME: &str = "bt-indexer checkpoint";

async fn connect(database_url: &str) -> anyhow::Result<Store> {
    let settings = PoolSettings {
        max_connections: 1,
        application_name: APPLICATION_NAME,
        ..PoolSettings::ingest()
    };
    let store = Store::connect(database_url, settings).await?;
    store.check_version(SchemaUse::Write).await?;

    Ok(store)
}

/// The job's row, or the error that says the job has none.
async fn stored(store: &Store, worker: &str) -> anyhow::Result<Checkpoint> {
    match store.checkpoint(worker).await {
        Err(StoreError::NotFound) => bail!(
            "{worker} has no checkpoint. The next `bt-indexer ingest` creates it from \
             jobs.{worker}.start"
        ),
        row => Ok(row?),
    }
}

/// Takes the ingest lock, which a running `ingest` holds.
async fn lock(database_url: &str) -> anyhow::Result<IngestLock> {
    IngestLock::acquire(database_url, APPLICATION_NAME)
        .await
        .context(
            "a checkpoint changes only while no `bt-indexer ingest` runs against the database. \
         Stop it first",
        )
}

/// Every job's checkpoint row as a table. A block or a time the row does not hold yet is `-`.
pub(crate) async fn show(database_url: &str) -> anyhow::Result<String> {
    let store = connect(database_url).await?;
    let rows: Vec<_> = store.checkpoints().await?.iter().map(row).collect();

    Ok(table(HEADER, &rows))
}

fn row(cp: &Checkpoint) -> [String; 6] {
    let or_none = |text: Option<String>| text.unwrap_or_else(|| NONE.to_owned());
    [
        cp.worker.clone(),
        or_none(cp.start.map(|start| start.to_string())),
        thousands(cp.start_block.get()),
        or_none(cp.start_block_ts.map(|ts| ts.to_string())),
        or_none(cp.committed().map(|block| thousands(block.get()))),
        or_none(cp.last_block_ts.map(|ts| ts.to_string())),
    ]
}

/// Deletes the checkpoint of `worker`, so that the next `ingest` creates it again from
/// `jobs.<worker>.start`. Without `yes` it changes nothing and says what it would do.
///
/// The rows the job stored stay. Each is a fact about one block, and it stays true. A row below
/// the new start block is outside the job's new history: no yield counts it, and the table's
/// retention policy drops it.
pub(crate) async fn reset(database_url: &str, worker: &str, yes: bool) -> anyhow::Result<String> {
    let store = connect(database_url).await?;
    if !yes {
        let cp = stored(&store, worker).await?;
        bail!(
            "`checkpoint reset {worker}` deletes the checkpoint of {worker}, which starts at \
             block {} and is at block {}. The rows that {worker} stored stay. The next \
             `bt-indexer ingest` starts {worker} again from jobs.{worker}.start. Run the \
             command again with --yes",
            cp.start_block,
            cp.last_block,
        );
    }
    let _lock = lock(database_url).await?;
    let cp = stored(&store, worker).await?;
    store.delete_checkpoint(worker).await?;

    Ok(format!(
        "deleted the checkpoint of {worker}, which started at block {} and was at block {}. \
         The rows that {worker} stored stay. The next `bt-indexer ingest` starts {worker} again \
         from jobs.{worker}.start",
        cp.start_block, cp.last_block,
    ))
}

/// Moves the checkpoint of `worker` back to `block`, so that the next `ingest` reads the job
/// again from the block after it. Without `yes` it changes nothing and says what it would do.
///
/// It only moves a job back, and only inside its history. A move forward would leave blocks
/// unread inside the history, where a yield would count them as blocks that earned nothing.
/// The time of `block` is not stored, so the row has no `last_block_ts` until the job's next
/// commit, and a yield measured up to that time is `null` until then.
pub(crate) async fn set(
    database_url: &str,
    worker: &str,
    block: BlockNumber,
    yes: bool,
) -> anyhow::Result<String> {
    let store = connect(database_url).await?;
    let lock = if yes {
        Some(lock(database_url).await?)
    } else {
        None
    };
    let cp = stored(&store, worker).await?;
    if block >= cp.last_block {
        bail!(
            "{worker} is at block {}. `checkpoint set` only moves a job back, to a block below \
             that. To start {worker} at a later block, set jobs.{worker}.start to \
             `block:{block}` and run `bt-indexer checkpoint reset {worker} --yes`",
            cp.last_block,
        );
    }
    if block.next() < Some(cp.start_block) {
        bail!(
            "the history of {worker} starts at block {}. `checkpoint set` moves a job back \
             inside its history, so the lowest block it takes is the one before that. To start \
             {worker} at an earlier block, set jobs.{worker}.start to `block:{block}` and run \
             `bt-indexer checkpoint reset {worker} --yes`",
            cp.start_block,
        );
    }
    if lock.is_none() {
        bail!(
            "`checkpoint set {worker} {block}` moves the checkpoint of {worker} from block {} \
             back to block {block}. The next `bt-indexer ingest` reads {worker} again from the \
             block after it. Run the command again with --yes",
            cp.last_block,
        );
    }
    store.rewind_checkpoint(worker, block).await?;

    Ok(format!(
        "moved the checkpoint of {worker} from block {} back to block {block}. The next \
         `bt-indexer ingest` reads {worker} again from the block after it. Until the first \
         commit of that run, a yield that takes its time from {worker} is null",
        cp.last_block,
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::support;
    use bt_domain::Start;
    use bt_store::{CheckpointUpdate, lock_checkpoint};
    use chrono::{TimeZone, Utc};

    const START: u32 = 9_267_662;
    const LAST: u32 = 9_490_003;

    /// A database where `epochs` started at `START` from a window of 31 days and has committed
    /// through `LAST`, and `prices` has a row with nothing committed.
    async fn database() -> (Store, String) {
        let (store, url) = support::test_db_with_url().await;
        let window: Start = "window:31d".parse().unwrap();
        let start = BlockNumber::new(START);
        store
            .create_checkpoint("epochs", start, window)
            .await
            .unwrap();
        let head = BlockNumber::new(LAST);
        store
            .create_checkpoint("prices", head, Start::Head)
            .await
            .unwrap();
        let ts = |secs| bt_domain::Timestamp(Utc.timestamp_opt(secs, 0).unwrap());
        let committed = CheckpointUpdate {
            worker: "epochs",
            last_block: head,
            last_block_ts: ts(1_762_953_504),
            first_block_ts: ts(1_760_275_104),
            target_block: head,
            blocks_per_sec: 0.1,
        };
        let mut tx = store.begin().await.unwrap();
        let locked = lock_checkpoint(&mut tx, committed).await.unwrap().unwrap();
        locked.advance(&mut tx).await.unwrap();
        tx.commit().await.unwrap();

        (store, url)
    }

    async fn workers(store: &Store) -> Vec<String> {
        let rows = store.checkpoints().await.unwrap();
        rows.into_iter().map(|cp| cp.worker).collect()
    }

    fn message(result: anyhow::Result<String>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    #[tokio::test]
    async fn show_prints_each_row_with_its_start_setting_and_its_times() {
        let (_store, url) = database().await;

        let shown = show(&url).await.unwrap();

        assert_eq!(
            shown,
            [
                "WORKER  START       START BLOCK  START TIME            LAST BLOCK  LAST TIME",
                "epochs  window:31d  9,267,662    2025-10-12T13:18:24Z  9,490,003   2025-11-12T13:18:24Z",
                "prices  head        9,490,003    -                     -           -",
            ]
            .join("\n")
        );
    }

    #[tokio::test]
    async fn reset_without_yes_changes_nothing_and_says_what_it_would_do() {
        let (store, url) = database().await;

        let refused = reset(&url, "epochs", false).await;

        assert_eq!(
            message(refused),
            "`checkpoint reset epochs` deletes the checkpoint of epochs, which starts at block \
             9267662 and is at block 9490003. The rows that epochs stored stay. The next \
             `bt-indexer ingest` starts epochs again from jobs.epochs.start. Run the command \
             again with --yes"
        );
        assert_eq!(workers(&store).await, ["epochs", "prices"]);
    }

    #[tokio::test]
    async fn reset_refuses_while_an_ingest_holds_the_lock_and_deletes_the_row_without_it() {
        let (store, url) = database().await;
        let ingest = IngestLock::acquire(&url, "bt-indexer ingest lock")
            .await
            .unwrap();

        let under_the_lock = reset(&url, "epochs", true).await;
        let kept = workers(&store).await;
        drop(ingest);
        let free = async {
            loop {
                match reset(&url, "epochs", true).await {
                    Err(err) if err.is::<StoreError>() => {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    done => return done,
                }
            }
        };
        let done = support::within(free).await;

        assert_eq!(
            message(under_the_lock),
            "a checkpoint changes only while no `bt-indexer ingest` runs against the database. \
             Stop it first: another `bt-indexer ingest` is running against this database. One \
             database takes one ingest process"
        );
        assert_eq!(kept, ["epochs", "prices"]);
        assert_eq!(
            done.unwrap(),
            "deleted the checkpoint of epochs, which started at block 9267662 and was at block \
             9490003. The rows that epochs stored stay. The next `bt-indexer ingest` starts \
             epochs again from jobs.epochs.start"
        );
        assert_eq!(workers(&store).await, ["prices"]);
    }

    #[tokio::test]
    async fn reset_of_a_job_without_a_row_says_so() {
        let (_store, url) = database().await;

        for yes in [false, true] {
            assert_eq!(
                message(reset(&url, "baskets", yes).await),
                "baskets has no checkpoint. The next `bt-indexer ingest` creates it from \
                 jobs.baskets.start"
            );
        }
    }

    #[tokio::test]
    async fn set_moves_a_job_back_inside_its_history() {
        let (store, url) = database().await;

        let planned = set(&url, "epochs", BlockNumber::new(9_400_000), false).await;
        let before = store.checkpoint("epochs").await.unwrap().last_block;
        let moved = set(&url, "epochs", BlockNumber::new(9_400_000), true).await;

        assert_eq!(
            message(planned),
            "`checkpoint set epochs 9400000` moves the checkpoint of epochs from block 9490003 \
             back to block 9400000. The next `bt-indexer ingest` reads epochs again from the \
             block after it. Run the command again with --yes"
        );
        assert_eq!(before, BlockNumber::new(LAST));
        assert_eq!(
            moved.unwrap(),
            "moved the checkpoint of epochs from block 9490003 back to block 9400000. The next \
             `bt-indexer ingest` reads epochs again from the block after it. Until the first \
             commit of that run, a yield that takes its time from epochs is null"
        );
        let cp = store.checkpoint("epochs").await.unwrap();
        assert_eq!(cp.last_block, BlockNumber::new(9_400_000));
        assert_eq!(cp.start_block, BlockNumber::new(START));
        let shown = show(&url).await.unwrap();
        assert_eq!(
            shown.lines().nth(1),
            Some("epochs  window:31d  9,267,662    2025-10-12T13:18:24Z  9,400,000   -")
        );
    }

    #[tokio::test]
    async fn set_refuses_a_block_outside_the_history_and_names_the_way_to_start_there() {
        let (store, url) = database().await;

        let forward = set(&url, "epochs", BlockNumber::new(9_500_000), true).await;
        let below = set(&url, "epochs", BlockNumber::new(9_000_000), true).await;

        assert_eq!(
            message(forward),
            "epochs is at block 9490003. `checkpoint set` only moves a job back, to a block \
             below that. To start epochs at a later block, set jobs.epochs.start to \
             `block:9500000` and run `bt-indexer checkpoint reset epochs --yes`"
        );
        assert_eq!(
            message(below),
            "the history of epochs starts at block 9267662. `checkpoint set` moves a job back \
             inside its history, so the lowest block it takes is the one before that. To start \
             epochs at an earlier block, set jobs.epochs.start to `block:9000000` and run \
             `bt-indexer checkpoint reset epochs --yes`"
        );
        let cp = store.checkpoint("epochs").await.unwrap();
        assert_eq!(cp.last_block, BlockNumber::new(LAST));
    }

    #[tokio::test]
    async fn set_refuses_while_an_ingest_holds_the_lock() {
        let (store, url) = database().await;
        let _ingest = IngestLock::acquire(&url, "bt-indexer ingest lock")
            .await
            .unwrap();

        let refused = set(&url, "epochs", BlockNumber::new(9_400_000), true).await;

        assert!(
            message(refused).starts_with("a checkpoint changes only while no `bt-indexer ingest`"),
        );
        let cp = store.checkpoint("epochs").await.unwrap();
        assert_eq!(cp.last_block, BlockNumber::new(LAST));
    }
}
