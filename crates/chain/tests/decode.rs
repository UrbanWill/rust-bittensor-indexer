//! Decodes recorded blocks offline, through `Chain<FixtureSource>`.

use bt_chain::{Chain, FixtureError, FixtureSource};
use bt_domain::{BlockNumber, PriceSource, Prices, SpecVersion};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use subxt::ext::codec::{Decode, Encode};
use subxt::ext::frame_metadata::{RuntimeMetadata, RuntimeMetadataPrefixed};

type TestResult = Result<(), Box<dyn Error>>;

/// The upgrade block of spec 490, which spec 488 executed.
const UPGRADE_490: u32 = 9_478_217;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// A `Chain` over the repository's `fixtures/`, holding only `cases`.
fn chain(cases: &[&str]) -> Result<Chain<FixtureSource>, FixtureError> {
    Ok(Chain::new(FixtureSource::load(&fixtures(), cases)?))
}

/// Runs `Chain::prices` at `block` over the fixtures in `dir`, holding only `case`.
async fn prices_in(dir: &Path, case: &str, block: u32) -> Result<Prices, Box<dyn Error>> {
    let chain = Chain::new(FixtureSource::load(dir, &[case])?);
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    Ok(chain.prices(at).await?)
}

/// Runs `Chain::prices` at `block` over the repository's fixture `case`.
async fn prices(case: &str, block: u32) -> Result<Prices, Box<dyn Error>> {
    prices_in(&fixtures(), case, block).await
}

#[tokio::test]
async fn spec_233_block_state() -> TestResult {
    let chain = chain(&["spec_233_block_state"])?;
    let at = chain.block_ref(BlockNumber::new(4_920_351)).await?;
    insta::assert_debug_snapshot!(chain.block_state(at).await?);
    Ok(())
}

#[tokio::test]
async fn prices_upgrade_block_4920350() -> TestResult {
    let prices = prices("prices_upgrade_block_4920350", 4_920_350).await?;
    assert!(prices.points.is_empty(), "{:?}", prices.points);
    insta::assert_debug_snapshot!(prices);
    Ok(())
}

#[tokio::test]
async fn prices_233() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_233", 4_920_351).await?);
    Ok(())
}

#[tokio::test]
async fn prices_before_290() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_before_290", 5_947_547).await?);
    Ok(())
}

#[tokio::test]
async fn prices_from_290() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_from_290", 5_947_549).await?);
    Ok(())
}

#[tokio::test]
async fn prices_before_391() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_before_391", 7_782_856).await?);
    Ok(())
}

#[tokio::test]
async fn prices_from_391() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_from_391", 7_782_858).await?);
    Ok(())
}

#[tokio::test]
async fn prices_before_423() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_before_423", 8_486_592).await?);
    Ok(())
}

#[tokio::test]
async fn prices_from_423() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_from_423", 8_486_594).await?);
    Ok(())
}

#[tokio::test]
async fn prices_upgrade_block_9478217() -> TestResult {
    let chain = chain(&["prices_upgrade_block_9478217"])?;
    let block = BlockNumber::new(UPGRADE_490);
    let at = chain.block_ref(block).await?;
    let prices = chain.prices(at).await?;

    let parent = BlockNumber::new(UPGRADE_490 - 1);
    assert_eq!(
        chain.source().served(),
        [
            (block, SpecVersion::new(490)),
            (parent, SpecVersion::new(488)),
        ]
    );
    assert_eq!(prices.source, PriceSource::AllSubnetsApi);
    insta::assert_debug_snapshot!(prices);
    Ok(())
}

#[tokio::test]
async fn prices_head() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_head", 9_490_000).await?);
    Ok(())
}

/// A directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn upgrade_block_storage_metadata_9478217() -> TestResult {
    const CASE: &str = "prices_upgrade_block_9478217";
    let dir = TempDir(std::env::temp_dir().join(format!(
        "bt-chain-upgrade-block-storage-metadata-{}",
        std::process::id()
    )));
    fs::create_dir_all(dir.0.join("state"))?;
    fs::create_dir_all(dir.0.join("metadata"))?;
    let case = format!("state/{CASE}.json");
    fs::copy(fixtures().join(&case), dir.0.join(&case))?;
    fs::copy(
        fixtures().join("metadata/488.scale"),
        dir.0.join("metadata/488.scale"),
    )?;

    let bytes = fs::read(fixtures().join("metadata/490.scale"))?;
    let mut md = RuntimeMetadataPrefixed::decode(&mut bytes.as_slice())?;
    let RuntimeMetadata::V16(v16) = &mut md.1 else {
        return Err("the metadata of spec 490 is not V16".into());
    };
    let storage = v16
        .pallets
        .iter_mut()
        .find(|p| p.name == "SubtensorModule")
        .and_then(|p| p.storage.as_mut())
        .ok_or("spec 490 declares no SubtensorModule storage")?;
    let before = storage.entries.len();
    storage.entries.retain(|e| e.name != "SubnetTAO");
    assert_eq!(storage.entries.len(), before - 1);
    fs::write(dir.0.join("metadata/490.scale"), md.encode())?;

    let prices = prices_in(&dir.0, CASE, UPGRADE_490).await?;
    assert_eq!(prices.points.len(), 128);
    Ok(())
}
