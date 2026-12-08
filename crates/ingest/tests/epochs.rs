#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! The `epochs` job over recorded blocks, into a real database.

mod support;

use bt_chain::{Chain, FixtureSource};
use bt_domain::BlockNumber;
use bt_ingest::{EpochsJob, Job, RunnerError, open_checkpoint, run_range};
use bt_store::{Store, StoreError};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

const BEFORE_432: u32 = 8_636_145;
const POST_261: u32 = 9_260_479;
/// The block of `epochs_pre_261`, whose spec does not declare `TotalHotkeyAlphaLastEpoch`.
const PRE_261: u32 = 4_999_997;
const MEASURED_HEAD: BlockNumber = BlockNumber::new(9_490_862);

type Row = (DateTime<Utc>, i32, i32, Vec<u8>, i64, i64);

fn recorded() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn chain(case: &str) -> Chain<FixtureSource> {
    support::chain(FixtureSource::load(&recorded(), &[case]).unwrap())
}

struct Moved(PathBuf);

impl Moved {
    fn new(case: &str, block: u32) -> Moved {
        let dir = Moved(std::env::temp_dir().join(format!(
            "bt-ingest-epochs-{case}-{block}-{}",
            std::process::id()
        )));
        let _ = fs::remove_dir_all(&dir.0);
        fs::create_dir_all(dir.0.join("state")).unwrap();
        std::os::unix::fs::symlink(recorded().join("metadata"), dir.0.join("metadata")).unwrap();
        let path = recorded().join(format!("state/{case}.json"));
        let mut fixture: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        fixture["block"] = block.into();
        let path = dir.0.join(format!("state/{case}.json"));
        fs::write(path, serde_json::to_vec(&fixture).unwrap()).unwrap();
        dir
    }

    fn chain(&self, case: &str) -> Chain<FixtureSource> {
        support::chain(FixtureSource::load(&self.0, &[case]).unwrap())
    }
}

impl Drop for Moved {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn stored(store: &Store) -> Vec<Row> {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_as(
        "SELECT ts, block_number, netuid, hotkey, dividend, stake_at_epoch \
         FROM epoch_dividend ORDER BY netuid, hotkey, ts",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap()
}

async fn expected(chain: &Chain<FixtureSource>, block: u32) -> Vec<Row> {
    let at = chain.block_ref(BlockNumber::new(block)).await.unwrap();
    let epochs = chain.epochs(at).await.unwrap();
    epochs
        .dividends
        .iter()
        .map(|d| {
            (
                epochs.state.ts.0,
                i32::try_from(block).unwrap(),
                i32::from(d.netuid.get()),
                d.hotkey.bytes().to_vec(),
                i64::try_from(d.dividend).unwrap(),
                i64::try_from(d.stake_at_epoch.unwrap()).unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_job_stores_each_nonzero_dividend_of_an_epoch_with_its_stake() {
    let want = expected(&chain("epochs_before_432"), BEFORE_432).await;
    let store = support::test_db().await;

    support::within(run_range(
        EpochsJob,
        chain("epochs_before_432"),
        &store,
        support::blocks(BEFORE_432..=BEFORE_432),
    ))
    .await
    .unwrap();

    let rows = stored(&store).await;
    assert_eq!(rows, want);
    assert_eq!(rows.len(), 58);
    assert!(rows.iter().all(|row| row.4 > 0));
    let cp = store.checkpoint(EpochsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(BEFORE_432));
}

#[tokio::test]
async fn a_block_with_no_epoch_writes_no_rows_and_advances_the_checkpoint() {
    let next = POST_261 + 1;
    let dir = Moved::new("epochs_post_261", next);
    let at_its_block = expected(&chain("epochs_post_261"), POST_261).await;
    assert!(!at_its_block.is_empty());
    let store = support::test_db().await;

    support::within(run_range(
        EpochsJob,
        dir.chain("epochs_post_261"),
        &store,
        support::blocks(next..=next),
    ))
    .await
    .unwrap();

    assert_eq!(stored(&store).await, []);
    let cp = store.checkpoint(EpochsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(next));
}

#[tokio::test]
async fn a_dividend_with_no_stake_at_epoch_stops_the_job_and_names_the_block() {
    let store = support::test_db().await;

    let err = support::within(run_range(
        EpochsJob,
        chain("epochs_pre_261"),
        &store,
        support::blocks(PRE_261..=PRE_261),
    ))
    .await
    .unwrap_err();

    assert!(
        matches!(
            err,
            RunnerError::Store(StoreError::Missing { block, .. })
                if block == BlockNumber::new(PRE_261)
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains("block 4999997"), "{err}");
    assert_eq!(stored(&store).await, []);
    let cp = store.checkpoint(EpochsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(PRE_261 - 1));
}

#[tokio::test]
async fn a_fresh_job_starts_32_days_before_the_head() {
    let store = support::test_db().await;

    let cp = open_checkpoint(&store, &EpochsJob, MEASURED_HEAD, None)
        .await
        .unwrap();

    assert_eq!(cp.start_block, BlockNumber::new(9_490_862 - 230_400));
}
