pub(crate) mod fixture;
pub(crate) mod metadata;
mod specs;
mod validators;

use crate::cli::ChainCmd;
use crate::{config, node};
use bt_chain::{BlockSource, Chain, Decodes, Item, declares};
use bt_domain::{BlockNumber, BlockRef};
use std::time::Duration;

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

pub(crate) async fn chain(cmd: ChainCmd) -> anyhow::Result<()> {
    let node = config::load::<config::Node>()?;
    match cmd {
        ChainCmd::Spec { block } => {
            let chain = node::chain(&node.chain).await?;
            let s = block_at(&chain, block).await?;
            println!(
                "block={} hash={:?} executed_by={} state={}",
                s.number, s.hash, s.spec.executed_by, s.spec.state
            );
        }
        ChainCmd::Metadata { block } => {
            let chain = node::chain(&node.chain).await?;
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
            let rpc_timeout = rpc_timeout_ms.map(Duration::from_millis);
            let chain = node::chain_over(&node.chain, |node| node, rpc_timeout).await?;
            let at = block_at(&chain, block).await?;
            let (ts, spec) = chain.timestamp(at).await?;
            println!(
                "executed_by={} state={} decoded_with={spec} ts={ts}",
                at.spec.executed_by, at.spec.state
            )
        }
        ChainCmd::Prices { block } => {
            let chain = node::chain(&node.chain).await?;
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
            let chain = node::chain(&node.chain).await?;
            specs::run(&chain, from).await?
        }
        ChainCmd::Validators { block, stake } => validators::run(&node.chain, block, stake).await?,
    }

    Ok(())
}
