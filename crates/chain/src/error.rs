//! Errors from the node and from decoding chain data.

use bt_domain::{BlockNumber, BlockRef, Disposition, HasDisposition, MathError, SpecVersion};
use std::time::Duration;

use crate::Decodes;

/// Errors from the node, classified by what the node sent (D22).
#[derive(Debug, thiserror::Error)]
pub enum ChainError {
    /// The socket dropped. The client is reconnecting, and the call was not replayed.
    #[error("node connection lost, client is reconnecting")]
    Disconnected(#[source] Box<subxt::Error>),
    /// The node answered JSON-RPC `-32029` or `-32004`.
    #[error("rpc request limit reached")]
    RateLimited(#[source] Box<subxt::Error>),
    /// The call ran past `rpc_timeout`, or past the client's own request timeout.
    #[error("{method} at block {block} timed out after {after:?}")]
    Timeout {
        /// The RPC method, such as `chain_getBlockHash`.
        method: &'static str,
        /// The block the call was for.
        block: BlockNumber,
        /// How long the call ran.
        after: Duration,
    },
    /// The node answered JSON-RPC `-32603` or `-32000`. It failed on its side, and the same
    /// request can succeed later.
    #[error("{method} at block {block} failed on the node with code {code}: {message}")]
    ServerError {
        /// The RPC method.
        method: &'static str,
        /// The block the call was for.
        block: BlockNumber,
        /// The JSON-RPC error code.
        code: i32,
        /// The node's message.
        message: String,
    },
    /// The node has no block with this number yet. A node that lags behind a finalized head
    /// answers this until it catches up.
    #[error("block {0} not found on node")]
    BlockNotFound(BlockNumber),
    /// The node's finalized head is below this block, and an earlier answer reported a finalized
    /// head at or past it. The URL reached a node that is behind, and it catches up.
    #[error("the node has not finalized block {0}, which an earlier answer reported as finalized")]
    BlockNotFinalized(BlockNumber),
    /// No finalized head the node has reported is at or past this block, so nothing says that
    /// the block exists. The node did not know the block, or was not asked for it.
    #[error("block {0} is past every finalized head the node has reported")]
    BlockPastHead(BlockNumber),
    /// The node returned no header for the hash it gave as its finalized head.
    #[error("the node has no header for the finalized head it reported")]
    HeadNotFound,
    /// The node prunes old state, and the state of this block is gone.
    #[error(
        "the node keeps no state for block {block}, which {method} asked for. \
         Set chain.urls to an archive node"
    )]
    StatePruned {
        /// The RPC method.
        method: &'static str,
        /// The block whose state the node no longer holds.
        block: BlockNumber,
    },
    /// The node served no metadata for this spec.
    #[error("no metadata for spec {0}")]
    MetadataMissing(SpecVersion),
    /// A value did not decode with the metadata picked for it.
    #[error(transparent)]
    Decode(#[from] DecodeError),
    /// A figure computed from decoded values, such as a validator's weighted stake, does not fit
    /// its integer type.
    #[error(transparent)]
    Math(#[from] MathError),
    /// A node error that no arm of `classify` matches.
    #[error("unclassified node error")]
    Unknown(#[source] Box<subxt::Error>),
}

impl ChainError {
    /// Builds an `Unknown` error that says `what` went wrong.
    pub(crate) fn other(what: impl Into<String>) -> Self {
        Self::Unknown(Box::new(subxt::Error::other_str(what.into())))
    }
}

impl HasDisposition for ChainError {
    fn disposition(&self) -> Disposition {
        match self {
            Self::Disconnected(_)
            | Self::RateLimited(_)
            | Self::Timeout { .. }
            | Self::ServerError { .. }
            | Self::BlockNotFound(_)
            | Self::BlockNotFinalized(_)
            | Self::HeadNotFound => Disposition::Retry,
            Self::Decode(DecodeError {
                kind: DecodeKind::State,
                ..
            }) => Disposition::StopJob,
            Self::Decode(DecodeError {
                kind: DecodeKind::Event,
                ..
            }) => Disposition::StopProcess,
            // A retry asks the same node, which answers the same. The operator changes
            // `chain.urls`, or the block number, and starts again.
            Self::StatePruned { .. } | Self::BlockPastHead(_) => Disposition::StopProcess,
            Self::MetadataMissing(_) | Self::Math(_) | Self::Unknown(_) => Disposition::StopProcess,
        }
    }
}

/// A value or event that did not decode with the metadata picked for it.
#[derive(Debug, thiserror::Error)]
#[error("decode {item} at block {block} (spec {spec})")]
pub struct DecodeError {
    /// What was being decoded.
    pub kind: DecodeKind,
    /// The block the bytes came from.
    pub block: BlockNumber,
    /// The spec whose metadata the decode used.
    pub spec: SpecVersion,
    /// The storage entry, runtime API method, or event.
    pub item: &'static str,
    /// The underlying decode failure.
    #[source]
    pub reason: Box<dyn std::error::Error + Send + Sync>,
}

impl DecodeError {
    /// Builds the error for a storage value or runtime API result of `at` that did not decode.
    /// `of` picks the spec whose metadata the decode used.
    pub(crate) fn state(
        at: BlockRef,
        of: Decodes,
        item: &'static str,
        reason: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self {
            kind: DecodeKind::State,
            block: at.number,
            spec: of.spec(at),
            item,
            reason: reason.into(),
        }
    }

    pub(crate) fn event(
        block: BlockNumber,
        spec: SpecVersion,
        item: &'static str,
        reason: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self {
            kind: DecodeKind::Event,
            block,
            spec,
            item,
            reason: reason.into(),
        }
    }
}

/// The kind of data a `DecodeError` was decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeKind {
    /// A storage value or runtime API result.
    State,
    /// An event.
    Event,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_figure_that_overflows_stops_the_process() {
        let err = ChainError::from(MathError::Overflow {
            what: "global_weighted_stake",
        });

        assert_eq!(err.disposition(), Disposition::StopProcess);
        assert_eq!(err.to_string(), "global_weighted_stake overflowed");
    }
}
