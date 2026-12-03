//! Decodes raw storage values with a metadata the caller picks.

use bt_domain::{BlockRef, Timestamp};
use subxt::Metadata;
use subxt::ext::frame_decode::storage::{
    StorageTypeInfo, decode_default_storage_value_with_info, decode_storage_value_with_info,
    encode_storage_key,
};
use subxt::ext::scale_decode::IntoVisitor;

use crate::source::Values;
use crate::{DecodeError, Decodes, Item, declares};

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

    let info = md
        .storage_info(pallet, entry)
        .map_err(|e| DecodeError::state(at, Decodes::Storage, entry, e.into_owned()))?;

    match bytes {
        Some(mut bytes) => {
            decode_storage_value_with_info(&mut bytes, &info, md.types(), T::into_visitor())
                .map(Some)
                .map_err(|e| DecodeError::state(at, Decodes::Storage, entry, e))
        }
        None => decode_default_storage_value_with_info(&info, md.types(), T::into_visitor())
            .map_err(|e| DecodeError::state(at, Decodes::Storage, entry, e)),
    }
}

/// Decodes the value of `pallet.entry` at `at`. An entry that `md` does not declare is an error.
pub(crate) fn decode_declared<T: IntoVisitor>(
    md: &Metadata,
    at: BlockRef,
    pallet: &'static str,
    entry: &'static str,
    bytes: Option<&[u8]>,
) -> Result<T, DecodeError> {
    decode_value(md, at, pallet, entry, bytes)?.ok_or_else(|| {
        DecodeError::state(
            at,
            Decodes::Storage,
            entry,
            format!("{pallet}.{entry} is not declared"),
        )
    })
}

pub(crate) fn timestamp_key(md: &Metadata, at: BlockRef) -> Result<Vec<u8>, DecodeError> {
    encode_storage_key("Timestamp", "Now", (), md, md.types())
        .map_err(|e| DecodeError::state(at, Decodes::Storage, "Now", e))
}

pub(crate) fn decode_timestamp(
    md: &Metadata,
    at: BlockRef,
    values: &mut Values<'_>,
) -> Result<Timestamp, DecodeError> {
    let bytes = values.next(at, "Now")?;
    let ms: u64 = decode_declared(md, at, "Timestamp", "Now", bytes)?;
    let ms = i64::try_from(ms).map_err(|e| DecodeError::state(at, Decodes::Storage, "Now", e))?;
    chrono::DateTime::from_timestamp_millis(ms)
        .map(Timestamp)
        .ok_or_else(|| DecodeError::state(at, Decodes::Storage, "Now", "Timestamp out of range"))
}
