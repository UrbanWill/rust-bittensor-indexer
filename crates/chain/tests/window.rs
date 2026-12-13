#![allow(clippy::unwrap_used)]
//! The search for the first block of a window of chain time, against a fixture chain whose
//! blocks tell the time: the block it finds, the blocks it probes, and the calls it makes.

use bt_chain::{Chain, FixtureSource, RpcLimits, Runtimes, VersionTable};
use bt_domain::{BlockNumber, BlockState, SpecVersion, StoredRuntime};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The recorded head. Spec 490 executed it, and spec 488 the blocks two days before it.
const HEAD: u32 = 9_490_003;
const HEAD_MS: u64 = 1_762_953_504_000;
const TWO_DAYS: Duration = Duration::from_secs(2 * 86_400);
const FLOOR: BlockNumber = BlockNumber::new(4_920_350);

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn metadata(spec: u32) -> Vec<u8> {
    fs::read(fixtures().join(format!("metadata/{spec}.scale"))).unwrap()
}

/// A block every 12 s.
fn steady(n: BlockNumber) -> u64 {
    HEAD_MS - 12_000 * u64::from(HEAD - n.get())
}

/// One slot in 200 is missed, so 200 blocks take 201 slots.
fn with_missed_slots(n: BlockNumber) -> u64 {
    let back = u64::from(HEAD - n.get());
    HEAD_MS - 12_000 * (back + back / 200)
}

/// The recorded head over the seeded spec table, with `ms_at` as the time of every block that
/// records none.
fn source(ms_at: fn(BlockNumber) -> u64) -> FixtureSource {
    FixtureSource::load(&fixtures(), &["prices_head_9490003"])
        .unwrap()
        .with_specs(VersionTable::seed().unwrap())
        .with_metadata(SpecVersion::new(488), metadata(488))
        .with_clock(ms_at)
}

/// A chain over `source` that holds the metadata of `cached` already, as a run holds the specs
/// it stored.
fn chain(source: FixtureSource, cached: &[u32]) -> Chain<FixtureSource> {
    let stored: Vec<StoredRuntime> = cached
        .iter()
        .map(|&spec| StoredRuntime {
            spec: SpecVersion::new(spec),
            first_block: BlockNumber::new(0),
            metadata: metadata(spec),
        })
        .collect();
    Chain::new(source, RpcLimits::default(), CancellationToken::new())
        .with_runtimes(Runtimes::from_stored(stored))
}

/// The head of `chain` with the time `ms_at` gives it.
async fn head(chain: &Chain<FixtureSource>, ms_at: fn(BlockNumber) -> u64) -> BlockState {
    let at = chain.finalized_head().await.unwrap();
    let ms = i64::try_from(ms_at(at.number)).unwrap();
    let ts = bt_domain::Timestamp(chrono::DateTime::from_timestamp_millis(ms).unwrap());

    BlockState { at, ts }
}

fn asked(chain: &Chain<FixtureSource>) -> Vec<u32> {
    let asked = chain.source().take_asked();
    asked.into_iter().map(BlockNumber::get).collect()
}

#[tokio::test]
async fn a_window_on_a_steady_chain_costs_two_probes_of_two_calls_each() {
    let chain = chain(source(steady), &[488, 490]);
    let head = head(&chain, steady).await;
    let (calls, _) = (chain.calls(), asked(&chain));

    let first = chain.first_block_of_window(head, TWO_DAYS, FLOOR).await;

    assert_eq!(first.unwrap(), BlockNumber::new(HEAD - 14_400));
    assert_eq!(
        asked(&chain),
        [HEAD - 14_400, HEAD - 14_400, HEAD - 14_401, HEAD - 14_401],
        "a block hash and one storage read for each probe"
    );
    assert_eq!(chain.calls() - calls, 4);
}

#[tokio::test]
async fn a_window_on_a_chain_that_misses_slots_starts_at_the_first_block_inside_it() {
    let chain = chain(source(with_missed_slots), &[488, 490]);
    let head = head(&chain, with_missed_slots).await;
    let (calls, _) = (chain.calls(), asked(&chain));

    let first = chain.first_block_of_window(head, TWO_DAYS, FLOOR).await;

    let first = first.unwrap();
    let target = HEAD_MS - 2 * 86_400_000;
    assert_eq!(first, BlockNumber::new(9_475_674));
    assert!(with_missed_slots(first) >= target);
    assert!(with_missed_slots(first.prev().unwrap()) < target);
    assert_eq!(chain.calls() - calls, 8, "four probes");
    let probed: Vec<u32> = asked(&chain).into_iter().step_by(2).collect();
    assert_eq!(probed, [9_475_603, 9_475_675, 9_475_674, 9_475_673]);
}

#[tokio::test]
async fn the_first_probe_with_a_spec_that_is_not_cached_fetches_its_metadata_in_four_calls() {
    let chain = chain(source(steady), &[490]);
    let head = head(&chain, steady).await;
    let (calls, _) = (chain.calls(), asked(&chain));

    let first = chain.first_block_of_window(head, TWO_DAYS, FLOOR).await;

    assert_eq!(first.unwrap(), BlockNumber::new(HEAD - 14_400));
    assert_eq!(chain.calls() - calls, 8);
    assert_eq!(
        asked(&chain),
        [
            HEAD - 14_400,
            HEAD - 14_401,
            HEAD - 14_401,
            HEAD - 14_401,
            HEAD - 14_401,
            HEAD - 14_400,
            HEAD - 14_401,
            HEAD - 14_401,
        ],
        "the metadata is fetched at the parent of the first probe"
    );
}

#[tokio::test]
async fn a_window_that_reaches_below_the_floor_starts_at_the_floor() {
    let chain = chain(source(steady), &[488, 490]);
    let head = head(&chain, steady).await;
    let floor = BlockNumber::new(HEAD - 1_000);

    let first = chain.first_block_of_window(head, TWO_DAYS, floor).await;

    assert_eq!(first.unwrap(), floor);
}
