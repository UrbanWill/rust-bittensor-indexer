//! Decodes recorded blocks offline, through `Chain<FixtureSource>`.

use bt_chain::{Chain, FixtureError, FixtureSource};
use bt_domain::BlockNumber;
use std::error::Error;
use std::path::Path;

type TestResult = Result<(), Box<dyn Error>>;

/// A `Chain` over the repository's `fixtures/`, holding only `cases`.
fn chain(cases: &[&str]) -> Result<Chain<FixtureSource>, FixtureError> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    Ok(Chain::new(FixtureSource::load(&fixtures, cases)?))
}

#[tokio::test]
async fn spec_233_block_state() -> TestResult {
    let chain = chain(&["spec_233_block_state"])?;
    let at = chain.block_ref(BlockNumber::new(4_920_351)).await?;
    insta::assert_debug_snapshot!(chain.block_state(at).await?);
    Ok(())
}
