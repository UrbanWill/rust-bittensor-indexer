//! `chain specs`: list every runtime upgrade from a start block to the finalized head.

use bt_chain::{BlockSource, Chain};
use bt_domain::BlockNumber;
use std::io::{self, Write};

/// Prints `spec,first_block`, the base row (the spec of `from`'s state, at `from`), then one row
/// per upgrade after `from`. Each row is flushed as it is found, so an interrupted run keeps them.
pub(crate) async fn run<S: BlockSource>(chain: &Chain<S>, from: BlockNumber) -> anyhow::Result<()> {
    let head = chain.finalized_head().await?.number;
    let mut out = io::stdout();
    writeln!(out, "spec,first_block")?;
    writeln!(out, "{},{from}", chain.spec(from).await?)?;
    out.flush()?;

    let mut lo = from;
    while let Some((block, spec)) = chain.next_upgrade(lo, head).await? {
        writeln!(out, "{spec},{block}")?;
        out.flush()?;
        lo = block;
    }
    Ok(())
}
