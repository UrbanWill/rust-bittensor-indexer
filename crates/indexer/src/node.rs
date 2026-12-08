//! Connects a subcommand to the archive node.

use crate::config::ChainConfig;
use bt_chain::{BlockSource, Chain, ConnectError, SubxtSource, connect};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Connects to the archive node at the first of `chain`'s URLs. A node that gives no answer
/// within `rpc_timeout` is an error, so a wrong URL ends the start and does not hang it.
pub async fn source(
    chain: &ChainConfig,
    rpc_timeout: Duration,
) -> Result<SubxtSource, ConnectError> {
    let client = connect(&chain.exposed_urls(), 0, rpc_timeout).await?;

    Ok(SubxtSource::new(client))
}

/// A chain over the node of `chain` as `wrap` shows it, for a subcommand that makes its calls and
/// exits. It has the limits of `chain`, and nothing cancels its calls.
pub async fn chain_over<S: BlockSource>(
    chain: &ChainConfig,
    wrap: impl FnOnce(SubxtSource) -> S,
) -> Result<Chain<S>, ConnectError> {
    let limits = chain.limits();
    let node = source(chain, limits.timeout).await?;

    Ok(Chain::new(wrap(node), limits, CancellationToken::new()))
}

/// A chain over the node of `config`, as `chain_over` builds it.
pub async fn chain(config: &ChainConfig) -> Result<Chain<SubxtSource>, ConnectError> {
    chain_over(config, |node| node).await
}
