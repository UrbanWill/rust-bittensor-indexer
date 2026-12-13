//! The commands for development: `chain`, `fixture` and `metadata`.

use crate::cli::{ChainCmd, FixtureCmd, MetadataCmd};
use crate::{config, fixture, metadata, node, specs, validators};
use bt_chain::{BlockSource, Chain, Decodes, Item, declares};
use bt_domain::{BlockNumber, BlockRef};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Reads block `block`, or the finalized head when `block` is `None`.
async fn block_at<S: BlockSource>(
    chain: &Chain<S>,
    block: Option<BlockNumber>,
) -> anyhow::Result<BlockRef> {
    let at = match block {
        Some(n) => chain.block_ref(n).await?,
        None => chain.finalized_head().await?,
    };

    Ok(at)
}

/// Runs a `chain` command.
pub(crate) async fn chain(cmd: ChainCmd) -> anyhow::Result<()> {
    match cmd {
        ChainCmd::Spec { block } => {
            let chain = node::chain(&config::load::<config::Node>()?.chain).await?;
            let s = block_at(&chain, block).await?;
            println!(
                "block={} hash={:?} executed_by={} state={}",
                s.number, s.hash, s.spec.executed_by, s.spec.state
            );
        }
        ChainCmd::Metadata { block } => {
            let chain = node::chain(&config::load::<config::Node>()?.chain).await?;
            let at = block_at(&chain, block).await?;
            let (spec, md) = chain.metadata(at, Decodes::RuntimeApi).await?;
            let yn = |b: bool| if b { "yes" } else { "no" };
            println!(
                "spec={spec} SubtensorModule.SubnetTAO={} SwapRuntimeApi.current_alpha_price_all={}",
                yn(declares(&md, Item::Storage("SubtensorModule", "SubnetTAO"))),
                yn(declares(
                    &md,
                    Item::Api("SwapRuntimeApi", "current_alpha_price_all")
                )),
            );
        }
        ChainCmd::Read {
            block,
            rpc_timeout_ms,
        } => {
            let node = config::load::<config::Node>()?;
            let mut limits = node.chain.limits();
            let source = node::source(&node.chain, limits.timeout).await?;
            if let Some(ms) = rpc_timeout_ms {
                limits.timeout = Duration::from_millis(ms);
            }
            let chain = Chain::new(source, limits, CancellationToken::new());
            let at = block_at(&chain, block).await?;
            let (ts, spec) = chain.timestamp(at).await?;
            println!(
                "executed_by={} state={} decoded_with={spec} ts={ts}",
                at.spec.executed_by, at.spec.state
            )
        }
        ChainCmd::Prices { block } => {
            let chain = node::chain(&config::load::<config::Node>()?.chain).await?;
            let at = block_at(&chain, block).await?;
            let prices = chain.prices(at).await?;
            println!(
                "spec={} source={:?} subnets={}",
                at.spec.state,
                prices.source,
                prices.points.len()
            );
            for p in &prices.points {
                println!(
                    "netuid={} price={} tao_reserve={} alpha_reserve={}",
                    p.netuid, p.price, p.tao_reserve, p.alpha_reserve
                );
            }
        }
        ChainCmd::Specs { from } => {
            let chain = node::chain(&config::load::<config::Node>()?.chain).await?;
            specs::run(&chain, from).await?
        }
        ChainCmd::Validators { block, stake } => {
            validators::run(&config::load::<config::Node>()?.chain, block, stake).await?
        }
    }

    Ok(())
}

/// Runs a `fixture` command.
pub(crate) async fn fixture(cmd: FixtureCmd) -> anyhow::Result<()> {
    match cmd {
        FixtureCmd::Record { block, case, read } => {
            fixture::record(&config::load::<config::Node>()?.chain, block, &case, read).await?
        }
    }

    Ok(())
}

/// Runs a `metadata` command.
pub(crate) async fn metadata(cmd: MetadataCmd) -> anyhow::Result<()> {
    match cmd {
        MetadataCmd::Diff => metadata::diff(&config::load::<config::Node>()).await?,
    }

    Ok(())
}
