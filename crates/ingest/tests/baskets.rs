#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! The `baskets` job over recorded blocks, into a real database.

mod support;

use bt_chain::{Chain, FixtureSource, VersionTable};
use bt_domain::BlockNumber;
use bt_ingest::{BasketsJob, Job, basket_floor, open_checkpoint, run_range};
use bt_store::Store;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

const HEAD: u32 = 9_490_000;
const MEASURED_HEAD: BlockNumber = BlockNumber::new(9_490_862);
/// The storage prefix of every `SubtensorModule` entry. The fixture's other key is `Timestamp.Now`.
const SUBTENSOR_PREFIX: &str = "0x658faa385070e074c85bf6b568cf0555";

type Row = (i32, Vec<u8>, String, String, i64);

fn recorded() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn chain(case: &str) -> Chain<FixtureSource> {
    support::chain(FixtureSource::load(&recorded(), &[case]).unwrap())
}

struct Unstored {
    dir: PathBuf,
    hotkey: Vec<u8>,
}

impl Unstored {
    fn new(case: &str) -> Unstored {
        let dir = std::env::temp_dir().join(format!(
            "bt-ingest-baskets-{case}-unstored-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("state")).unwrap();
        std::os::unix::fs::symlink(recorded().join("metadata"), dir.join("metadata")).unwrap();
        let state = format!("state/{case}.json");
        let mut fixture: Value =
            serde_json::from_slice(&fs::read(recorded().join(&state)).unwrap()).unwrap();
        let entry = fixture["storage"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|e| {
                e["key"].as_str().unwrap().starts_with(SUBTENSOR_PREFIX)
                    && e["value"] != "0x00000000000000000000000000000000"
            })
            .unwrap();
        let key = hex(entry["key"].as_str().unwrap());
        entry["value"] = Value::Null;
        fs::write(dir.join(&state), serde_json::to_vec(&fixture).unwrap()).unwrap();
        let hotkey = key[key.len() - 32..].to_vec();
        Unstored { dir, hotkey }
    }

    fn chain(&self, case: &str) -> Chain<FixtureSource> {
        support::chain(FixtureSource::load(&self.dir, &[case]).unwrap())
    }
}

impl Drop for Unstored {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn hex(s: &str) -> Vec<u8> {
    let s = s.trim_start_matches("0x");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

async fn stored(store: &Store) -> Vec<Row> {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_as(
        "SELECT block_number, hotkey, rate_bits::text, shares::text, nav_tao \
         FROM basket_snapshot ORDER BY hotkey, ts",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap()
}

async fn expected(chain: &Chain<FixtureSource>, block: u32) -> Vec<Row> {
    let at = chain.block_ref(BlockNumber::new(block)).await.unwrap();
    chain
        .baskets(at)
        .await
        .unwrap()
        .baskets
        .iter()
        .map(|b| {
            (
                i32::try_from(block).unwrap(),
                b.hotkey.bytes().to_vec(),
                b.rate_bits.unwrap().to_string(),
                b.shares.to_string(),
                i64::try_from(b.nav_tao.get()).unwrap(),
            )
        })
        .collect()
}

async fn run(chain: Chain<FixtureSource>, store: &Store) {
    support::within(run_range(
        BasketsJob,
        chain,
        store,
        support::blocks(HEAD..=HEAD),
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn the_job_stores_one_row_per_basket_of_its_block() {
    let want = expected(&chain("baskets_head"), HEAD).await;
    let store = support::test_db().await;

    run(chain("baskets_head"), &store).await;

    let rows = stored(&store).await;
    assert_eq!(rows.len(), 191);
    assert_eq!(rows, want);
    let cp = store.checkpoint(BasketsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(HEAD));
}

#[tokio::test]
async fn a_basket_with_no_stored_rate_stores_the_metadata_default_of_0() {
    let fixture = Unstored::new("baskets_head");
    let recorded = expected(&chain("baskets_head"), HEAD).await;
    let store = support::test_db().await;

    run(fixture.chain("baskets_head"), &store).await;

    let rows = stored(&store).await;
    assert_eq!(rows.len(), 191);
    for (row, was) in rows.iter().zip(&recorded) {
        if row.1 == fixture.hotkey {
            assert_ne!(was.2, "0");
            assert_eq!(row.2, "0");
        } else {
            assert_eq!(row, was);
        }
    }
    assert!(rows.iter().any(|row| row.1 == fixture.hotkey));
}

#[tokio::test]
async fn a_fresh_job_starts_at_the_first_multiple_of_500_in_its_window() {
    let store = support::test_db().await;
    let floor = basket_floor(&VersionTable::seed().unwrap());

    let cp = open_checkpoint(&store, &BasketsJob, MEASURED_HEAD, floor)
        .await
        .unwrap();

    assert_eq!(cp.start_block, BlockNumber::new(9_260_500));
}

#[tokio::test]
async fn a_fresh_job_never_starts_below_the_first_block_spec_441_executes() {
    let store = support::test_db().await;
    let floor = basket_floor(&VersionTable::seed().unwrap());

    let cp = open_checkpoint(&store, &BasketsJob, BlockNumber::new(8_800_000), floor)
        .await
        .unwrap();

    assert_eq!(cp.start_block, BlockNumber::new(8_766_000));
}
