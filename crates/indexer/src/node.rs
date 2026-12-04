//! Connects a subcommand to the archive node.

use bt_chain::{BlockSource, Chain, ConnectError, RpcLimits, SubxtSource, connect};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Connects to the archive node at `url`. A node that gives no answer within `rpc_timeout` is an
/// error, so a wrong URL ends the start and does not hang it.
pub async fn source(url: &str, rpc_timeout: Duration) -> Result<SubxtSource, ConnectError> {
    let urls = [url.to_owned()];
    let client = connect(&urls, 0, rpc_timeout).await?;

    Ok(SubxtSource::new(client))
}

/// A chain over the node at `url` as `wrap` shows it, for a subcommand that makes its calls and
/// exits. It has the default limits, and nothing cancels its calls.
pub async fn chain_over<S: BlockSource>(
    url: &str,
    wrap: impl FnOnce(SubxtSource) -> S,
) -> Result<Chain<S>, ConnectError> {
    let limits = RpcLimits::default();
    let node = source(url, limits.timeout).await?;

    Ok(Chain::new(wrap(node), limits, CancellationToken::new()))
}

/// A chain over the node at `url`, as `chain_over` builds it.
pub async fn chain(url: &str) -> Result<Chain<SubxtSource>, ConnectError> {
    chain_over(url, |node| node).await
}
