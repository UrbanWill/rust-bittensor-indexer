//! Connects a subcommand to the archive node.

use crate::config::ChainConfig;
use bt_chain::{BlockSource, Chain, ConnectError, SubxtSource, connect};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Connects to the archive node at the one URL of `chain`. A node that gives no answer
/// within `rpc_timeout` is an error, so a wrong URL ends the start and does not hang it.
pub(crate) async fn source(
    chain: &ChainConfig,
    rpc_timeout: Duration,
) -> Result<SubxtSource, ConnectError> {
    connect(&chain.exposed_urls(), 0, rpc_timeout).await
}

/// A chain over the node of `chain` as `wrap` shows it, for a subcommand that makes its calls and
/// exits. It has the limits of `chain`, and nothing cancels its calls. With `rpc_timeout`, its
/// calls time out after that instead, and the connect still takes the timeout of `chain`.
pub(crate) async fn chain_over<S: BlockSource>(
    chain: &ChainConfig,
    wrap: impl FnOnce(SubxtSource) -> S,
    rpc_timeout: Option<Duration>,
) -> Result<Chain<S>, ConnectError> {
    let mut limits = chain.limits();
    let node = source(chain, limits.timeout).await?;
    if let Some(timeout) = rpc_timeout {
        limits.timeout = timeout;
    }

    Ok(Chain::new(wrap(node), limits, CancellationToken::new()))
}

/// A chain over the node of `config`, as `chain_over` builds it.
pub(crate) async fn chain(config: &ChainConfig) -> Result<Chain<SubxtSource>, ConnectError> {
    chain_over(config, |node| node, None).await
}
