//! Errors from the node and from decoding chain data.

use bt_domain::{BlockNumber, BlockRef, Disposition, HasDisposition, MathError, SpecVersion};
use std::fmt;
use std::time::Duration;

use crate::Decodes;

/// A node call: its RPC method, and the block it was made for. `block` is `None` for a call
/// made before any block number is known, which is the read of the finalized head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    /// The RPC method, such as `chain_getBlockHash`.
    pub method: &'static str,
    /// The block the call was for.
    pub block: Option<BlockNumber>,
}

impl Call {
    /// The call of `method` for block `block`.
    pub fn at(method: &'static str, block: BlockNumber) -> Call {
        Call {
            method,
            block: Some(block),
        }
    }

    /// The call of `method` for the finalized head, whose number is not known yet.
    pub fn head(method: &'static str) -> Call {
        Call {
            method,
            block: None,
        }
    }
}

impl fmt::Display for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.block {
            Some(block) => write!(f, "{} at block {block}", self.method),
            None => write!(f, "{} for the finalized head", self.method),
        }
    }
}

/// Errors from the node, classified by what the node sent (D22). Each one that a node call
/// returns names the call, and the JSON-RPC code when the node sent one.
#[derive(Debug, thiserror::Error)]
pub enum ChainError {
    /// The socket dropped. The client is reconnecting, and the call was not replayed.
    #[error("{call}: the node connection was lost, and the client is reconnecting")]
    Disconnected {
        /// The call that was in flight.
        call: Call,
        /// What the client reported.
        #[source]
        source: Box<subxt::Error>,
    },
    /// The node answered JSON-RPC `-32029` or `-32004`.
    #[error("{call}: the node limited the request rate with code {code}")]
    RateLimited {
        /// The call the node limited.
        call: Call,
        /// The JSON-RPC error code.
        code: i32,
    },
    /// The call ran past `rpc_timeout`, or past the client's own request timeout.
    #[error("{call} timed out after {after:?}")]
    Timeout {
        /// The call.
        call: Call,
        /// How long the call ran.
        after: Duration,
    },
    /// The node answered JSON-RPC `-32603` or `-32000`. It failed on its side, and the same
    /// request can succeed later.
    #[error("{call} failed on the node with code {code}: {message}")]
    ServerError {
        /// The call.
        call: Call,
        /// The JSON-RPC error code.
        code: i32,
        /// The node's message, with the node's URL redacted.
        message: String,
    },
    /// The node has no block with this number yet. A node that lags behind a finalized head
    /// answers this until it catches up.
    #[error("{method} at block {block}: the node does not have the block yet")]
    BlockNotFound {
        /// The RPC method whose answer said so.
        method: &'static str,
        /// The block.
        block: BlockNumber,
    },
    /// The node's finalized head is below this block, and an earlier answer reported a finalized
    /// head at or past it. The URL reached a node that is behind, and it catches up.
    #[error(
        "{method} at block {block}: the node has not finalized the block, which an earlier \
         answer reported as finalized"
    )]
    BlockNotFinalized {
        /// The RPC method that was not sent, because its block is not finalized.
        method: &'static str,
        /// The block.
        block: BlockNumber,
    },
    /// No finalized head the node has reported is at or past this block, so nothing says that
    /// the block exists. The node did not know the block, or was not asked for it.
    #[error(
        "{method} at block {block}: the block is past every finalized head the node has reported"
    )]
    BlockPastHead {
        /// The RPC method whose answer said the block is unknown, or that was not sent.
        method: &'static str,
        /// The block.
        block: BlockNumber,
    },
    /// The node returned no header for the hash it gave as its finalized head.
    #[error("{method}: the node has no header for the finalized head it reported")]
    HeadNotFound {
        /// The RPC method whose answer said so.
        method: &'static str,
    },
    /// The node prunes old state, and the state of this block is gone.
    #[error(
        "{method} at block {block}: the node keeps no state for the block, and answered with \
         code {code}. Set chain.urls to an archive node"
    )]
    StatePruned {
        /// The RPC method.
        method: &'static str,
        /// The block whose state the node no longer holds.
        block: BlockNumber,
        /// The JSON-RPC error code.
        code: i32,
    },
    /// The answer to a storage query does not hold exactly the keys the request asked for. A
    /// node answers every key, with `null` for a key that has no value, so the answer was cut
    /// or changed on its way.
    #[error(
        "{method} at block {block}: the answer lacks {missing} of the {asked} keys asked for, \
         and holds {unasked} keys that were not asked for"
    )]
    StorageKeysMismatch {
        /// The RPC method.
        method: &'static str,
        /// The block the keys were read at.
        block: BlockNumber,
        /// How many distinct keys the request asked for.
        asked: usize,
        /// How many of them the answer does not hold.
        missing: usize,
        /// How many keys the answer holds that the request did not ask for.
        unasked: usize,
    },
    /// The node served no metadata for this spec.
    #[error("no metadata for spec {0}")]
    MetadataMissing(SpecVersion),
    /// The block a spec's metadata was to be fetched at runs another spec, so the spec table
    /// that labelled the block is wrong, and the metadata is neither used nor stored.
    #[error(
        "the metadata of spec {expected} was to be fetched at block {block}, whose state runs \
         spec {found}"
    )]
    SpecMismatch {
        /// The block.
        block: BlockNumber,
        /// The spec the table gave the block.
        expected: SpecVersion,
        /// The spec the node reports for the block.
        found: SpecVersion,
    },
    /// The metadata that `runtime_version` stores for a spec declares another spec, or none, in
    /// its `System` `Version` constant. An earlier run stored it under the wrong spec.
    #[error(
        "runtime_version stores metadata for spec {expected} that declares {}. Clear it as \
         docs/operations.md says, and the next run fetches it again",
        found.map_or_else(|| "no spec".to_owned(), |spec| format!("spec {spec}"))
    )]
    StoredMetadataMismatch {
        /// The spec the row is stored under.
        expected: SpecVersion,
        /// The spec the metadata declares.
        found: Option<SpecVersion>,
    },
    /// A value did not decode with the metadata picked for it.
    #[error(transparent)]
    Decode(#[from] DecodeError),
    /// A figure computed from decoded values, such as a validator's weighted stake, does not fit
    /// its integer type.
    #[error(transparent)]
    Math(#[from] MathError),
    /// A node error that no arm of `classify` matches.
    #[error("{call}: unclassified node error{}: {message}", code_text(*.code))]
    Unknown {
        /// The call.
        call: Call,
        /// The JSON-RPC error code, when the node answered with one.
        code: Option<i32>,
        /// What the client reported, with the node's URL redacted.
        message: String,
    },
    /// A cancel of the chain's token ended the retry of a call. Holds the error of the call's
    /// last attempt, whose text it shows and whose disposition it keeps.
    #[error(transparent)]
    Cancelled(Box<ChainError>),
    /// The indexer found something wrong on its own, such as answers that contradict each
    /// other, or a fixture that lacks a value. The text says what.
    #[error("{0}")]
    Unexpected(String),
}

fn code_text(code: Option<i32>) -> String {
    code.map(|code| format!(" with code {code}"))
        .unwrap_or_default()
}

impl ChainError {
    /// Builds an `Unexpected` error that says `what` went wrong.
    pub(crate) fn unexpected(what: impl Into<String>) -> Self {
        Self::Unexpected(what.into())
    }
}

impl HasDisposition for ChainError {
    fn disposition(&self) -> Disposition {
        match self {
            Self::Disconnected { .. }
            | Self::RateLimited { .. }
            | Self::Timeout { .. }
            | Self::ServerError { .. }
            | Self::BlockNotFound { .. }
            | Self::BlockNotFinalized { .. }
            | Self::HeadNotFound { .. }
            // The request is right and the answer is not whole, so the next attempt sends the
            // same request and can get a whole answer.
            | Self::StorageKeysMismatch { .. } => Disposition::Retry,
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
            Self::StatePruned { .. } | Self::BlockPastHead { .. } => Disposition::StopProcess,
            Self::MetadataMissing(_)
            | Self::SpecMismatch { .. }
            | Self::StoredMetadataMismatch { .. }
            | Self::Math(_)
            | Self::Unknown { .. }
            | Self::Unexpected(_) => Disposition::StopProcess,
            Self::Cancelled(last) => last.disposition(),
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
            what: "weighted_stake",
        });

        assert_eq!(err.disposition(), Disposition::StopProcess);
        assert_eq!(err.to_string(), "weighted_stake overflowed");
    }

    #[test]
    fn each_node_error_names_its_call() {
        let block = BlockNumber::new(4_920_350);
        let at = Call::at("state_call", block);
        let head = Call::head("chain_getFinalizedHead");
        let lost = subxt::Error::other_str("connection closed");
        let errors = [
            ChainError::Disconnected {
                call: at,
                source: Box::new(lost),
            },
            ChainError::RateLimited {
                call: head,
                code: -32029,
            },
            ChainError::Timeout {
                call: head,
                after: Duration::from_secs(90),
            },
            ChainError::ServerError {
                call: at,
                code: -32603,
                message: "Internal error".to_owned(),
            },
            ChainError::BlockNotFound {
                method: "chain_getBlockHash",
                block,
            },
            ChainError::BlockNotFinalized {
                method: "chain_getBlockHash",
                block,
            },
            ChainError::StorageKeysMismatch {
                method: "state_queryStorageAt",
                block,
                asked: 2,
                missing: 1,
                unasked: 0,
            },
            ChainError::BlockPastHead {
                method: "state_call",
                block,
            },
            ChainError::HeadNotFound {
                method: "chain_getHeader",
            },
            ChainError::StatePruned {
                method: "state_getKeysPaged",
                block,
                code: 4003,
            },
            ChainError::Unknown {
                call: at,
                code: Some(4003),
                message: "Execution failed".to_owned(),
            },
            ChainError::Unknown {
                call: head,
                code: None,
                message: "Codec error".to_owned(),
            },
        ];

        let shown = errors.map(|err| err.to_string());

        assert_eq!(
            shown,
            [
                "state_call at block 4920350: the node connection was lost, and the client is \
                 reconnecting",
                "chain_getFinalizedHead for the finalized head: the node limited the request \
                 rate with code -32029",
                "chain_getFinalizedHead for the finalized head timed out after 90s",
                "state_call at block 4920350 failed on the node with code -32603: Internal error",
                "chain_getBlockHash at block 4920350: the node does not have the block yet",
                "chain_getBlockHash at block 4920350: the node has not finalized the block, which \
                 an earlier answer reported as finalized",
                "state_queryStorageAt at block 4920350: the answer lacks 1 of the 2 keys asked \
                 for, and holds 0 keys that were not asked for",
                "state_call at block 4920350: the block is past every finalized head the node \
                 has reported",
                "chain_getHeader: the node has no header for the finalized head it reported",
                "state_getKeysPaged at block 4920350: the node keeps no state for the block, and \
                 answered with code 4003. Set chain.urls to an archive node",
                "state_call at block 4920350: unclassified node error with code 4003: Execution \
                 failed",
                "chain_getFinalizedHead for the finalized head: unclassified node error: Codec \
                 error",
            ]
        );
    }
}
