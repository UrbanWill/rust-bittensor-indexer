//! Encodes runtime API calls and decodes their results with a metadata the caller picks.

use bt_domain::BlockRef;
use subxt::Metadata;
use subxt::ext::frame_decode::runtime_apis::{
    decode_runtime_api_response, encode_runtime_api_inputs, encode_runtime_api_name,
};
use subxt::ext::frame_decode::storage::IntoEncodableValues;
use subxt::ext::scale_decode::IntoVisitor;

use crate::decode::state_error;
use crate::{DecodeError, RuntimeCall};

/// Builds the `{api}_{method}` call and its SCALE arguments. `md` is the `Decodes::RuntimeApi` metadata.
pub(crate) fn encode_call(
    md: &Metadata,
    at: BlockRef,
    api: &'static str,
    method: &'static str,
    args: impl IntoEncodableValues,
) -> Result<RuntimeCall, DecodeError> {
    let args = encode_runtime_api_inputs(api, method, args, md, md.types())
        .map_err(|e| state_error(at, at.spec.state, method, Box::new(e)))?;
    Ok(RuntimeCall {
        name: encode_runtime_api_name(api, method),
        args,
    })
}

/// Decodes the result of `api.method` with the same `md`, and fails on leftover bytes.
pub(crate) fn decode_call<T: IntoVisitor>(
    md: &Metadata,
    at: BlockRef,
    api: &'static str,
    method: &'static str,
    bytes: &[u8],
) -> Result<T, DecodeError> {
    let fail = |reason: Box<dyn std::error::Error + Send + Sync>| {
        state_error(at, at.spec.state, method, reason)
    };
    let mut cursor = bytes;
    let value =
        decode_runtime_api_response(api, method, &mut cursor, md, md.types(), T::into_visitor())
            .map_err(|e| fail(Box::new(e)))?;
    if cursor.is_empty() {
        Ok(value)
    } else {
        Err(fail(format!("{} leftover bytes", cursor.len()).into()))
    }
}
