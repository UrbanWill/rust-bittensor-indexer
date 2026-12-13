//! What a failed node request means, as a `ChainError` variant.

use bt_domain::{BlockNumber, SpecVersion};
use std::time::Duration;
use subxt::error::{
    BackendError, BlockError, EventsError, OfflineClientAtBlockError, OnlineClientAtBlockError,
    RpcError, RuntimeApiError, StorageError,
};
use subxt::rpcs::Error as RpcsError;
use subxt::rpcs::UserError;
use subxt::rpcs::client::reconnecting_rpc_client::Error as ReconnectingError;

use crate::{Call, ChainError, DecodeError, DecodeKind};

/// The error for a block the node does not know, as the answer to `call`. A block at or below
/// `head`, the highest finalized head the node has reported, exists, so the node lags and a
/// retry can find it. Nothing says that any other block exists. A call for the finalized head
/// has no block, and the head it asked for is the one the node does not know.
pub(super) fn not_found(call: Call, head: Option<BlockNumber>) -> ChainError {
    let method = call.method;
    match call.block {
        None => ChainError::HeadNotFound { method },
        Some(block) if head.is_some_and(|head| block <= head) => {
            ChainError::BlockNotFound { method, block }
        }
        Some(block) => ChainError::BlockPastHead { method, block },
    }
}
/// Turns a `subxt::Error` into a `ChainError` variant. `head` is the highest finalized head the
/// node has reported. The only wildcard arm in the crate is here.
pub(super) fn classify(
    err: subxt::Error,
    call: Call,
    spec: Option<SpecVersion>,
    head: Option<BlockNumber>,
    elapsed: Duration,
) -> ChainError {
    let unknown = |err: &subxt::Error, code| ChainError::Unknown {
        call,
        code,
        message: err.to_string(),
    };
    let decode = |err: subxt::Error| match (spec, call.block) {
        (Some(spec), Some(block)) => ChainError::Decode(DecodeError {
            kind: DecodeKind::State,
            block,
            spec,
            item: call.method,
            reason: Box::new(err),
        }),
        _ => unknown(&err, None),
    };
    let mut code = None;
    match rpc_error(&err) {
        Some(RpcsError::DisconnectedWillReconnect(_)) => {
            return ChainError::Disconnected {
                call,
                source: Box::new(err),
            };
        }
        Some(e) if is_request_timeout(e) => {
            return ChainError::Timeout {
                call,
                after: elapsed,
            };
        }
        Some(RpcsError::User(answer)) => {
            code = Some(answer.code);
            match (NodeAnswer::of(answer), call.block) {
                (Some(NodeAnswer::RateLimited), _) => {
                    return ChainError::RateLimited {
                        call,
                        code: answer.code,
                    };
                }
                (Some(NodeAnswer::StatePruned), Some(block)) => {
                    return ChainError::StatePruned {
                        method: call.method,
                        block,
                        code: answer.code,
                    };
                }
                (Some(NodeAnswer::UnknownBlock), _) => return not_found(call, head),
                (Some(NodeAnswer::ServerError), _) => {
                    return ChainError::ServerError {
                        call,
                        code: answer.code,
                        message: answer.message.clone(),
                    };
                }
                (Some(NodeAnswer::StatePruned) | None, _) => {}
            }
        }
        Some(RpcsError::Decode(_) | RpcsError::Deserialization(_)) => return decode(err),
        _ => {}
    }
    if err.is_disconnected_will_reconnect() {
        return ChainError::Disconnected {
            call,
            source: Box::new(err),
        };
    }
    match err {
        subxt::Error::OnlineClientAtBlockError(OnlineClientAtBlockError::BlockNotFound {
            ..
        }) => not_found(call, head),
        subxt::Error::OfflineClientAtBlockError(OfflineClientAtBlockError::MetadataNotFound {
            spec_version,
        }) => ChainError::MetadataMissing(SpecVersion::new(spec_version)),
        subxt::Error::OtherCodecError(_)
        | subxt::Error::StorageValueError(_)
        | subxt::Error::ModuleErrorDecodeError(_)
        | subxt::Error::RuntimeApiError(RuntimeApiError::CouldNotDecodeResponse(_))
        | subxt::Error::StorageError(StorageError::NoValueFound) => decode(err),
        subxt::Error::EventsError(ref e) if !matches!(e, EventsError::CannotFetchEventBytes(_)) => {
            decode(err)
        }
        other => unknown(&other, code),
    }
}

/// What a JSON-RPC error answer of the node means.
enum NodeAnswer {
    RateLimited,
    StatePruned,
    UnknownBlock,
    ServerError,
}

impl NodeAnswer {
    /// Reads an answer by its code and its message. The node sends a pruned state and an unknown
    /// block under one code, 4003 or 4001 by method, and a failing runtime API under 4003 too, so
    /// only the message tells them apart. The message is matched under any code, because a
    /// gateway in front of the node can pass the text on under a code of its own.
    fn of(answer: &UserError) -> Option<NodeAnswer> {
        let message = answer.message.to_ascii_lowercase();
        if RATE_LIMIT_CODES.contains(&answer.code) {
            Some(NodeAnswer::RateLimited)
        } else if message.contains(STATE_PRUNED) {
            Some(NodeAnswer::StatePruned)
        } else if UNKNOWN_BLOCK.iter().any(|text| message.contains(text)) {
            Some(NodeAnswer::UnknownBlock)
        } else if SERVER_ERROR_CODES.contains(&answer.code) {
            Some(NodeAnswer::ServerError)
        } else {
            None
        }
    }
}

/// What a node that prunes state says about a block whose state is gone, in lower case.
const STATE_PRUNED: &str = "state already discarded";

/// What a node says about a block it does not have, in lower case: `UnknownBlock: ...` from the
/// client, and `Api called for an unknown Block: ...` from the runtime API.
const UNKNOWN_BLOCK: [&str; 2] = ["unknownblock", "unknown block"];

/// JSON-RPC codes for a failure on the node's side: `-32603` is "Internal error", and `-32000`
/// is the first of the codes the specification leaves to the server.
const SERVER_ERROR_CODES: [i32; 2] = [-32603, -32000];

/// JSON-RPC codes that mean "slow down". The keyed node sends `-32029`. No node has sent `-32004`,
/// and no documentation names it, but mapping it costs nothing.
const RATE_LIMIT_CODES: [i32; 2] = [-32029, -32004];

/// The `subxt::rpcs::Error` inside a `subxt::Error`, wherever subxt nested it. The wrappers hold the
/// `BackendError` without `#[source]`, so `Error::source()` cannot reach it and each one is named here.
fn rpc_error(err: &subxt::Error) -> Option<&RpcsError> {
    let backend = match err {
        subxt::Error::OtherRpcClientError(e) => return Some(e),
        subxt::Error::BackendError(b) => b,
        subxt::Error::StorageError(
            StorageError::CannotFetchValue(b)
            | StorageError::CannotIterateValues(b)
            | StorageError::StreamFailure(b),
        ) => b,
        subxt::Error::RuntimeApiError(RuntimeApiError::CannotCallApi(b)) => b,
        subxt::Error::EventsError(EventsError::CannotFetchEventBytes(b)) => b,
        subxt::Error::BlockError(BlockError::CouldNotDownloadBlockHeader { reason, .. }) => reason,
        subxt::Error::OnlineClientAtBlockError(
            OnlineClientAtBlockError::CannotGetCurrentBlock { reason }
            | OnlineClientAtBlockError::CannotGetBlockHash { reason, .. }
            | OnlineClientAtBlockError::CannotGetBlockHeader { reason, .. }
            | OnlineClientAtBlockError::CannotGetSpecVersion { reason, .. },
        ) => reason,
        _ => return None,
    };
    match backend {
        BackendError::Rpc(RpcError::ClientError(e)) => Some(e),
        _ => None,
    }
}

/// The client's own request timeout. The reconnecting client boxes jsonrpsee's `RequestTimeout`
/// inside its own `Error::RpcError`, and the plain client boxes it bare, both inside
/// `subxt::rpcs::Error::Client`.
fn is_request_timeout(err: &RpcsError) -> bool {
    use subxt::ext::jsonrpsee::core::client::Error as Jsonrpsee;
    let RpcsError::Client(inner) = err else {
        return false;
    };
    matches!(
        inner.downcast_ref::<ReconnectingError>(),
        Some(ReconnectingError::RpcError(Jsonrpsee::RequestTimeout))
    ) || matches!(
        inner.downcast_ref::<Jsonrpsee>(),
        Some(Jsonrpsee::RequestTimeout)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::{Disposition, HasDisposition};

    const AT: BlockNumber = BlockNumber::new(4_920_350);
    const SPEC: SpecVersion = SpecVersion::new(233);

    fn rpc(e: RpcsError) -> subxt::Error {
        subxt::Error::OtherRpcClientError(e)
    }

    #[test]
    fn classify_reconnect_is_disconnected() {
        let e = rpc(RpcsError::DisconnectedWillReconnect("x".into()));
        let c = classify(e, Call::at("m", AT), Some(SPEC), None, Duration::ZERO);
        assert!(matches!(c, ChainError::Disconnected { .. }));
        assert_eq!(c.disposition(), Disposition::Retry);
    }

    #[test]
    fn classify_rate_limit_is_rate_limited() {
        for code in [-32029, -32004] {
            let u = subxt::rpcs::UserError {
                code,
                message: "Too Many Requests".into(),
                data: None,
            };
            let c = classify(
                rpc(RpcsError::User(u)),
                Call::at("m", AT),
                Some(SPEC),
                None,
                Duration::ZERO,
            );
            assert!(
                matches!(c, ChainError::RateLimited { code: c, .. } if c == code),
                "code {code}"
            );
        }
    }

    #[test]
    fn classify_codec_is_decode() {
        let e = subxt::Error::OtherCodecError(subxt::ext::codec::Error::from("bad"));
        let c = classify(
            e,
            Call::at("state_call", AT),
            Some(SPEC),
            None,
            Duration::ZERO,
        );
        assert!(matches!(
            c,
            ChainError::Decode(DecodeError {
                kind: DecodeKind::State,
                block: AT,
                spec: SPEC,
                item: "state_call",
                ..
            })
        ));
    }

    #[test]
    fn classify_codec_without_spec_is_unknown() {
        let e = subxt::Error::OtherCodecError(subxt::ext::codec::Error::from("bad"));
        let c = classify(
            e,
            Call::at("chain_getHeader", AT),
            None,
            None,
            Duration::ZERO,
        );
        assert!(matches!(c, ChainError::Unknown { code: None, .. }));
    }

    #[test]
    fn classify_client_request_timeout_is_timeout() {
        use subxt::ext::jsonrpsee::core::client::Error as Jsonrpsee;
        let reconnecting = ReconnectingError::RpcError(Jsonrpsee::RequestTimeout);
        let shapes: [Box<dyn std::error::Error + Send + Sync>; 2] =
            [Box::new(reconnecting), Box::new(Jsonrpsee::RequestTimeout)];

        for shape in shapes {
            let e = rpc(RpcsError::Client(shape));
            let c = classify(
                e,
                Call::at("state_call", AT),
                Some(SPEC),
                None,
                Duration::from_secs(60),
            );
            assert_eq!(
                c.to_string(),
                "state_call at block 4920350 timed out after 60s"
            );
            assert_eq!(c.disposition(), Disposition::Retry);
        }
    }
}
