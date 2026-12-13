//! Opens the client of a `SubxtSource`, and keeps the node's URL out of every error text.

use std::cmp::Reverse;
use std::time::Duration;
use subxt::rpcs::RpcClient;
use subxt::rpcs::client::ReconnectingRpcClient;
use subxt::rpcs::utils::url_is_secure;
use tokio::time;

use super::SubxtSource;

/// Why `connect` returned no client. The text names the URL by its place in `chain.urls` and
/// never holds the URL, because the URL carries the node's key.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// The node did not complete a connection in time.
    #[error("no answer from chain.urls[{index}] within {after:?}; a plain connect said: {plain}")]
    TimedOut {
        /// The place of the URL in `chain.urls`.
        index: usize,
        /// How long `connect` waited.
        after: Duration,
        /// What one attempt with a client that does not reconnect reported, such as a handshake
        /// the node rejected.
        plain: String,
    },
    /// No connection could be attempted.
    #[error("cannot connect to chain.urls[{index}]: {reason}")]
    Failed {
        /// The place of the URL in `chain.urls`.
        index: usize,
        /// What stopped the attempt, such as a URL that does not parse.
        reason: String,
    },
}

const CLIENT_TIMEOUT_MARGIN: Duration = Duration::from_secs(30);

const INSECURE_URL: &str = "the URL is neither wss nor https, and its host is not this machine";

const PLAIN_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

const REDACTED: &str = "<redacted>";

/// Connects to the node at `urls[index]` with a client that reconnects when its socket drops,
/// waits at most `rpc_timeout` for the first connection, and returns a source that reads
/// through it.
///
/// The client retries that one URL and never moves to another one. Its own request timeout is
/// set above `rpc_timeout`, which is the bound `Chain` puts on a call. An error text of the node
/// that the source keeps has the URL, its host, and its key redacted.
pub async fn connect(
    urls: &[String],
    index: usize,
    rpc_timeout: Duration,
) -> Result<SubxtSource, ConnectError> {
    let failed = |reason| ConnectError::Failed { index, reason };
    let url = urls
        .get(index)
        .ok_or_else(|| failed(format!("chain.urls holds {} URLs", urls.len())))?;
    // The reconnecting client connects to any URL. The URL carries the node's key, so it must
    // not travel in the clear.
    match url_is_secure(url) {
        Ok(true) => {}
        Ok(false) => return Err(failed(INSECURE_URL.to_owned())),
        Err(err) => return Err(failed(redact(&err.to_string(), url))),
    }

    let builder =
        ReconnectingRpcClient::builder().request_timeout(rpc_timeout + CLIENT_TIMEOUT_MARGIN);
    // Without the timeout a wrong URL would hang the start, because `build` retries the first
    // connection with no limit.
    match time::timeout(rpc_timeout, builder.build(url)).await {
        Ok(Ok(client)) => Ok(SubxtSource::new(RpcClient::new(client), url.clone())),
        Ok(Err(err)) => Err(failed(redact(&err.to_string(), url))),
        Err(_elapsed) => Err(ConnectError::TimedOut {
            index,
            after: rpc_timeout,
            plain: plain_connect(url, rpc_timeout.min(PLAIN_CONNECT_TIMEOUT)).await,
        }),
    }
}

/// That client reports a rejected handshake at once, where the reconnecting one keeps trying
/// and reports nothing.
async fn plain_connect(url: &str, timeout: Duration) -> String {
    match time::timeout(timeout, RpcClient::from_url(url)).await {
        Ok(Ok(_client)) => "it connected".to_owned(),
        Ok(Err(err)) => redact(&err.to_string(), url),
        Err(_elapsed) => format!("no answer within {timeout:?}"),
    }
}

/// A connect error can quote the URL whole, its host, or a redirect to a URL with the same key.
pub(super) fn redact(text: &str, url: &str) -> String {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path_starts = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let (authority, path_and_query) = after_scheme.split_at(path_starts);
    let host_and_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host_and_port.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => host_and_port,
    };

    let mut parts: Vec<&str> = path_and_query
        .split(['/', '?', '#', '&', '='])
        .chain([url, authority, host, host.trim_matches(['[', ']'])])
        .filter(|part| !part.is_empty())
        .collect();
    parts.sort_by_key(|part| Reverse(part.len()));
    parts
        .into_iter()
        .fold(text.to_owned(), |text, part| text.replace(part, REDACTED))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn connect_times_out_names_the_url_index() {
        // Nothing accepts on the listener, so the system completes each TCP connection and no
        // WebSocket handshake is ever answered.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let urls = [format!("ws://127.0.0.1:{port}/v2?apikey=s3cr3t")];
        let rpc_timeout = Duration::from_millis(200);
        let started = Instant::now();

        let err = connect(&urls, 0, rpc_timeout).await.err().unwrap();

        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            err.to_string(),
            "no answer from chain.urls[0] within 200ms; a plain connect said: no answer within 200ms"
        );
        let debug = format!("{err:?}");
        for part in ["127.0.0.1", &port.to_string(), "s3cr3t"] {
            assert!(!debug.contains(part), "{debug}");
        }
    }

    #[tokio::test]
    async fn connect_refuses_a_url_that_sends_the_key_in_the_clear() {
        let urls = ["ws://node.example/v2?apikey=s3cr3t".to_owned()];

        let err = connect(&urls, 0, Duration::from_secs(90))
            .await
            .err()
            .unwrap();

        assert_eq!(
            err.to_string(),
            format!("cannot connect to chain.urls[0]: {INSECURE_URL}")
        );
    }

    #[tokio::test]
    async fn connect_to_a_missing_url_fails_at_once() {
        let urls = ["wss://node.example/key".to_owned()];

        let err = connect(&urls, 1, Duration::from_secs(90))
            .await
            .err()
            .unwrap();

        assert_eq!(
            err.to_string(),
            "cannot connect to chain.urls[1]: chain.urls holds 1 URLs"
        );
    }

    #[test]
    fn redact_removes_the_url_its_host_and_its_key() {
        let url = "wss://archive.node.example:443/ws/k3y-in-the-path?apikey=s3cr3t";
        let quoted = [
            format!("RPC error: insecure URL: {url}"),
            "No IP address found for this hostname: archive.node.example".to_owned(),
            "redirected with status code: 301 and location: https://other.example/k3y-in-the-path/"
                .to_owned(),
            "status 403 for /ws?apikey=s3cr3t".to_owned(),
        ];

        let redacted = quoted.map(|text| redact(&text, url));

        assert_eq!(
            redacted,
            [
                "RPC error: insecure URL: <redacted>",
                "No IP address found for this hostname: <redacted>",
                "redirected with status code: 301 and location: https://other.example/<redacted>/",
                "status 403 for /<redacted>?<redacted>=<redacted>",
            ]
        );
    }

    #[test]
    fn redact_leaves_a_text_that_quotes_nothing_alone() {
        let text = "Connection rejected with status code: 403";

        assert_eq!(redact(text, "wss://node.example/key"), text);
    }
}
