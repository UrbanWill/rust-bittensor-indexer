//! `fixture record`: run one `Chain` read against a live node and save what it fetched.

use anyhow::Context;
use bt_chain::{Chain, Decodes, Recorder, SubxtSource};
use bt_domain::BlockNumber;
use clap::ValueEnum;
use std::path::Path;

/// The `Chain` read to record. Each is the method the decoder test calls.
#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum Read {
    /// `Chain::block_state`.
    BlockState,
    /// `Chain::prices`.
    Prices,
    /// `Chain::raw_events`.
    Events,
    /// `Chain::epochs`.
    Epochs,
    /// `Chain::baskets`.
    Baskets,
    /// `Chain::identities`.
    Identities,
    /// `Chain::validator_inputs`.
    Validators,
    /// `Chain::delegates`.
    Delegates,
}

/// Records `read` at `block` into `fixtures/state/<case>.json`, and the metadata of both of the
/// block's specs into `fixtures/metadata/<spec>.scale` where that file is missing.
pub async fn record(url: &str, block: BlockNumber, case: &str, read: Read) -> anyhow::Result<()> {
    let chain = Chain::new(Recorder::new(SubxtSource::connect(url).await?, block));
    let at = chain.block_ref(block).await?;
    // Both, even when the read needs one, so that an upgrade block records both specs' metadata.
    chain.metadata(at, Decodes::Storage).await?;
    chain.metadata(at, Decodes::RuntimeApi).await?;
    match read {
        Read::BlockState => drop(chain.block_state(at).await?),
        Read::Prices => drop(chain.prices(at).await?),
        Read::Events => drop(chain.raw_events(at).await?),
        Read::Epochs => drop(chain.epochs(at).await?),
        Read::Baskets => drop(chain.baskets(at).await?),
        Read::Identities => drop(chain.identities(at).await?),
        Read::Validators => drop(chain.validator_inputs(at).await?),
        Read::Delegates => drop(chain.delegates(at).await?),
    }

    let dir = Path::new("fixtures");
    let recorder = chain.source();
    let fixture = recorder
        .fixture()
        .with_context(|| format!("block {block} was never read"))?;
    println!("wrote {}", fixture.save(dir, case)?.display());
    for path in recorder.save_metadata(dir)? {
        println!("wrote {}", path.display());
    }
    Ok(())
}
