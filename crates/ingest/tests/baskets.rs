#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! The `baskets` job over recorded blocks, into a real database.

use bt_test_support::ingest as support;

use bt_chain::{Chain, FixtureSource, VersionTable};
use bt_domain::{BlockNumber, Checkpoint};
use bt_ingest::{BasketsJob, Job, basket_floor, open_checkpoint, run_range};
use bt_store::Store;
use serde_json::Value;

const HEAD: u32 = 9_490_000;
const MEASURED_HEAD: u32 = 9_490_862;
/// The storage prefix of every `SubtensorModule` entry. The fixture's other key is `Timestamp.Now`.
const SUBTENSOR_PREFIX: &str = "0x658faa385070e074c85bf6b568cf0555";

type Row = (i32, Vec<u8>, String, String, i64);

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
        .into_present()
        .unwrap()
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
    let want = expected(&support::recorded_chain("baskets_head"), HEAD).await;
    let store = support::test_db().await;

    run(support::recorded_chain("baskets_head"), &store).await;

    let rows = stored(&store).await;
    assert_eq!(rows.len(), 191);
    assert_eq!(rows, want);
    let cp = store.checkpoint(BasketsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(HEAD));
}

#[tokio::test]
async fn a_basket_with_no_stored_rate_stores_the_metadata_default_of_0() {
    let fixture = support::EditedFixtures::new("baskets-baskets_head-unstored");
    let mut hotkey = Vec::new();
    fixture.edit("baskets_head", |state| {
        let entry = state["storage"]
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
        hotkey = key[key.len() - 32..].to_vec();
    });
    let recorded = expected(&support::recorded_chain("baskets_head"), HEAD).await;
    let store = support::test_db().await;

    run(fixture.chain(&["baskets_head"]), &store).await;

    let rows = stored(&store).await;
    assert_eq!(rows.len(), 191);
    for (row, was) in rows.iter().zip(&recorded) {
        if row.1 == hotkey {
            assert_ne!(was.2, "0");
            assert_eq!(row.2, "0");
        } else {
            assert_eq!(row, was);
        }
    }
    assert!(rows.iter().any(|row| row.1 == hotkey));
}

/// Opens the job's checkpoint with its default start, at block `head` of a chain with a block
/// every 12 s.
async fn opened_at(head: u32) -> Checkpoint {
    let store = support::test_db().await;
    let floor = basket_floor(&VersionTable::seed().unwrap());
    let at = support::block_ref(head);
    let chain = support::timed_chain(head);

    open_checkpoint(
        &store,
        &chain,
        &BasketsJob,
        BasketsJob::DEFAULT_START,
        at,
        floor,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_fresh_job_starts_at_the_first_multiple_of_500_in_the_last_31_days() {
    let cp = opened_at(MEASURED_HEAD).await;

    assert_eq!(MEASURED_HEAD - 31 * 7_200, 9_267_662);
    assert_eq!(cp.start_block, BlockNumber::new(9_268_000));
}

#[tokio::test]
async fn a_fresh_job_never_starts_below_the_first_block_spec_441_executes() {
    let cp = opened_at(8_800_000).await;

    assert_eq!(cp.start_block, BlockNumber::new(8_766_000));
}
