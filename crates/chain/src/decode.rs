//! Decodes raw storage values with a metadata the caller picks.

use bt_domain::{BlockRef, SpecVersion, Timestamp};
use subxt::Metadata;
use subxt::ext::frame_decode::storage::{
    StorageTypeInfo, decode_default_storage_value_with_info, decode_storage_value_with_info,
    encode_storage_key,
};
use subxt::ext::scale_decode::IntoVisitor;

use crate::{DecodeError, DecodeKind, Item, declares};

/// Decodes the value of `pallet.entry` at `at`.
///
/// Returns `None` when `md` does not declare the entry. A declared entry with
/// no stored value (`bytes` is `None`) decodes the default bytes from `md`.
pub(crate) fn decode_value<T: IntoVisitor>(
    md: &Metadata,
    at: BlockRef,
    pallet: &'static str,
    entry: &'static str,
    bytes: Option<&[u8]>,
) -> Result<Option<T>, DecodeError> {
    if !declares(md, Item::Storage(pallet, entry)) {
        return Ok(None);
    }

    let fail = |reason: Box<dyn std::error::Error + Send + Sync>| {
        state_error(at, at.spec.executed_by, entry, reason)
    };

    let info = md
        .storage_info(pallet, entry)
        .map_err(|e| fail(Box::new(e.into_owned())))?;

    match bytes {
        Some(mut bytes) => {
            decode_storage_value_with_info(&mut bytes, &info, md.types(), T::into_visitor())
                .map(Some)
                .map_err(|e| fail(Box::new(e)))
        }
        None => decode_default_storage_value_with_info(&info, md.types(), T::into_visitor())
            .map_err(|e| fail(Box::new(e))),
    }
}

pub(crate) fn state_error(
    at: BlockRef,
    spec: SpecVersion,
    item: &'static str,
    reason: Box<dyn std::error::Error + Send + Sync>,
) -> DecodeError {
    DecodeError {
        kind: DecodeKind::State,
        block: at.number,
        spec,
        item,
        reason,
    }
}

pub(crate) fn timestamp_key(
    md: &Metadata,
    at: BlockRef,
    spec: SpecVersion,
) -> Result<Vec<u8>, DecodeError> {
    encode_storage_key("Timestamp", "Now", (), md, md.types())
        .map_err(|e| state_error(at, spec, "Now", Box::new(e)))
}

pub(crate) fn decode_timestamp(
    md: &Metadata,
    at: BlockRef,
    spec: SpecVersion,
    bytes: Option<&[u8]>,
) -> Result<Timestamp, DecodeError> {
    let fail =
        |reason: Box<dyn std::error::Error + Send + Sync>| state_error(at, spec, "Now", reason);
    let ms: u64 = decode_value(md, at, "Timestamp", "Now", bytes)?
        .ok_or_else(|| fail("Timestamp.Now is not declared".into()))?;
    let ms = i64::try_from(ms).map_err(|e| fail(Box::new(e)))?;
    let ts = chrono::DateTime::from_timestamp_millis(ms)
        .ok_or_else(|| fail("Timestamp out of range".into()))?;
    Ok(Timestamp(ts))
}
