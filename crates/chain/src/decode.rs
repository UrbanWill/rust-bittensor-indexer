//! Decodes raw storage values with a metadata the caller picks.

use bt_domain::{BlockRef, Timestamp};
use subxt::Metadata;
use subxt::ext::frame_decode::storage::{
    IntoEncodableValues, StorageTypeInfo, decode_default_storage_value_with_info,
    decode_storage_value_with_info, encode_storage_key,
};
use subxt::ext::scale_decode::IntoVisitor;

use crate::items::SUBTENSOR;
use crate::source::ByKey;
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

/// Encodes the storage key of `SubtensorModule.entry` for `keys`. Fewer keys than the entry
/// takes give the prefix of every entry under them.
pub(crate) fn storage_key<K: IntoEncodableValues>(
    md: &Metadata,
    at: BlockRef,
    entry: &'static str,
    keys: K,
) -> Result<Vec<u8>, DecodeError> {
    encode_storage_key(SUBTENSOR, entry, keys, md, md.types())
        .map_err(|e| DecodeError::state(at, Decodes::Storage, entry, e))
}

/// The storage entry of the block's time, in the `Timestamp` pallet.
const NOW: &str = "Now";

pub(crate) fn timestamp_key(md: &Metadata, at: BlockRef) -> Result<Vec<u8>, DecodeError> {
    encode_storage_key("Timestamp", NOW, (), md, md.types())
        .map_err(|e| DecodeError::state(at, Decodes::Storage, NOW, e))
}

/// Decodes `Timestamp.Now` from `values`, the answer to a read that asked for `key`, which
/// `timestamp_key` gave.
pub(crate) fn decode_timestamp(
    md: &Metadata,
    at: BlockRef,
    values: &ByKey<'_>,
    key: &[u8],
) -> Result<Timestamp, DecodeError> {
    let bytes = values.get(at, NOW, key)?;
    let ms: u64 = decode_declared(md, at, "Timestamp", NOW, bytes)?;
    let ms = i64::try_from(ms).map_err(|e| DecodeError::state(at, Decodes::Storage, NOW, e))?;
    chrono::DateTime::from_timestamp_millis(ms)
        .map(Timestamp)
        .ok_or_else(|| DecodeError::state(at, Decodes::Storage, NOW, "Timestamp out of range"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode_metadata;
    use bt_domain::{BlockHash, BlockNumber, SpecAt, SpecVersion};
    use std::fs;
    use std::path::Path;

    /// Block 8,636,190, the upgrade block of spec 432, which spec 424 executed.
    const AT: BlockRef = BlockRef {
        number: BlockNumber::new(8_636_190),
        hash: BlockHash([0; 32]),
        spec: SpecAt {
            executed_by: SpecVersion::new(424),
            state: SpecVersion::new(432),
        },
    };

    fn metadata_424() -> Metadata {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/metadata/424.scale");
        decode_metadata(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn a_declared_item_with_no_value_reads_its_metadata_default() {
        let md = metadata_424();
        let take: Option<u16> =
            decode_value(&md, AT, "SubtensorModule", "Delegates", None).unwrap();
        assert_eq!(take, Some(11_796));
        let weight: Option<u64> =
            decode_value(&md, AT, "SubtensorModule", "TaoWeight", None).unwrap();
        assert_eq!(weight, Some(971_718_665_099_567_868));
    }

    #[test]
    fn an_undeclared_item_is_absent_even_with_bytes() {
        let md = metadata_424();
        let rate: Option<i128> =
            decode_value(&md, AT, "SubtensorModule", "BasketRate", Some(&[0; 16])).unwrap();
        assert_eq!(rate, None);
        let err =
            decode_declared::<i128>(&md, AT, "SubtensorModule", "BasketRate", None).unwrap_err();
        assert_eq!(err.item, "BasketRate");
    }
}
