//! Learns runtime upgrades from the head, and fetches a spec's metadata when a read first needs
//! it, offline.

use bt_chain::{Chain, Decodes, FetchedMetadata, FixtureSource, RpcLimits, Runtimes, VersionTable};
use bt_domain::{BlockNumber, SpecVersion, StoredRuntime};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;

const CASE: &str = "prices_upgrade_block_9478217";
/// The upgrade block of spec 490, which spec 488 executed.
const UPGRADE: BlockNumber = BlockNumber::new(9_478_217);

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn metadata_file(spec: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    Ok(fs::read(fixtures().join(format!("metadata/{spec}.scale")))?)
}

fn fetched(spec: u32) -> Result<FetchedMetadata, Box<dyn Error>> {
    Ok(FetchedMetadata {
        spec: SpecVersion::new(spec),
        metadata: metadata_file(spec)?,
    })
}

fn chain(source: FixtureSource, runtimes: Runtimes) -> Chain<FixtureSource> {
    Chain::new(source, RpcLimits::default(), CancellationToken::new()).with_runtimes(runtimes)
}

fn reported(fetched: &mut UnboundedReceiver<FetchedMetadata>) -> Vec<FetchedMetadata> {
    std::iter::from_fn(|| fetched.try_recv().ok()).collect()
}

fn row(spec: u32, block: u32) -> (BlockNumber, SpecVersion) {
    (BlockNumber::new(block), SpecVersion::new(spec))
}

#[tokio::test]
async fn a_head_past_an_upgrade_gives_the_upgrade_block_and_fetches_no_metadata() -> TestResult {
    let chain_specs = VersionTable::parse("spec,first_block\n488,1\n490,1234\n")?;
    let source = FixtureSource::load(&fixtures(), &[CASE])?.with_specs(chain_specs);
    let chain = chain(source, Runtimes::default());
    let table = VersionTable::parse("spec,first_block\n488,1\n")?;
    let head = chain.block_ref(BlockNumber::new(1_500)).await?;
    chain.source().take_asked();

    let found = chain
        .upgrades_to(&table, Some(BlockNumber::new(1_000)), head)
        .await?;

    assert_eq!(found, [row(490, 1_234)]);
    let asked = chain.source().take_asked();
    assert_eq!(asked.iter().min(), Some(&BlockNumber::new(1_000)));
    assert_eq!(asked.iter().max(), Some(&BlockNumber::new(1_500)));
    assert_eq!(chain.source().served(), []);
    Ok(())
}

#[tokio::test]
async fn metadata_is_fetched_at_the_block_a_read_decodes_and_reported_once() -> TestResult {
    let source = FixtureSource::load(&fixtures(), &[CASE])?;
    let (runtimes, mut fetched_by_reads) = Runtimes::default().report_fetched();
    let chain = chain(source, runtimes);
    let at = chain.block_ref(UPGRADE).await?;

    let (storage_spec, _) = chain.metadata(at, Decodes::Storage).await?;
    let (api_spec, _) = chain.metadata(at, Decodes::RuntimeApi).await?;
    let first_reads = reported(&mut fetched_by_reads);
    chain.metadata(at, Decodes::Storage).await?;
    chain.metadata(at, Decodes::RuntimeApi).await?;

    assert_eq!(
        (storage_spec, api_spec),
        (SpecVersion::new(488), SpecVersion::new(490))
    );
    assert_eq!(first_reads, [fetched(488)?, fetched(490)?]);
    assert_eq!(reported(&mut fetched_by_reads), []);
    assert_eq!(
        chain.source().served(),
        [
            (UPGRADE.prev().ok_or("block 0")?, SpecVersion::new(488)),
            (UPGRADE, SpecVersion::new(490)),
        ],
        "each spec's metadata is fetched once, at the block the read is for"
    );
    Ok(())
}

#[tokio::test]
async fn stored_metadata_is_not_fetched_again() -> TestResult {
    let source = FixtureSource::load(&fixtures(), &[CASE])?;
    let stored = StoredRuntime {
        spec: SpecVersion::new(488),
        first_block: BlockNumber::new(9_442_681),
        metadata: metadata_file(488)?,
    };
    let (runtimes, mut fetched_by_reads) = Runtimes::load(vec![stored])?.report_fetched();
    let chain = chain(source, runtimes);
    let at = chain.block_ref(UPGRADE).await?;

    chain.metadata(at, Decodes::Storage).await?;
    chain.metadata(at, Decodes::RuntimeApi).await?;

    assert_eq!(reported(&mut fetched_by_reads), [fetched(490)?]);
    assert_eq!(chain.source().served(), [(UPGRADE, SpecVersion::new(490))]);
    Ok(())
}

#[tokio::test]
async fn reads_that_miss_one_spec_at_the_same_time_fetch_it_once() -> TestResult {
    let call_time = Duration::from_millis(5);
    let source = FixtureSource::load(&fixtures(), &[CASE])?.with_latency(call_time..=call_time);
    let (runtimes, mut fetched_by_reads) = Runtimes::default().report_fetched();
    let chain = chain(source, runtimes);
    let at = chain.block_ref(UPGRADE).await?;

    let read = || chain.metadata(at, Decodes::RuntimeApi);
    let (a, b, c, d) = tokio::join!(read(), read(), read(), read());

    for (spec, _) in [a?, b?, c?, d?] {
        assert_eq!(spec, SpecVersion::new(490));
    }
    assert_eq!(chain.source().served(), [(UPGRADE, SpecVersion::new(490))]);
    assert_eq!(reported(&mut fetched_by_reads), [fetched(490)?]);
    Ok(())
}
