//! The `limit` and the `cursor` of a list request.

use crate::ApiError;
use crate::extract::whole_number;
use bt_domain::{Alpha, Hotkey, NetUid};
use serde::Deserialize;
use utoipa::IntoParams;

/// The rows of a page when the request names no `limit`.
pub(crate) const DEFAULT_LIMIT: u32 = 100;

/// The most rows of a page. A larger `limit` answers 400.
pub(crate) const MAX_LIMIT: u32 = 1_000;

/// The `limit` and `cursor` of a list route, as the client sent them.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct PageQuery {
    /// The most rows to return, from 1 to 1000. Any other value answers 400.
    #[param(value_type = Option<u32>, default = 100, minimum = 1, maximum = 1000)]
    pub(crate) limit: Option<String>,
    /// The `next_cursor` of the page before. The answer starts after the last row of that
    /// page. Without it the answer starts at the first row.
    #[param(pattern = "^[0-9a-f]+$", example = "0200000064")]
    pub(crate) cursor: Option<String>,
}

/// The rows a page holds, from the `limit` of the query.
pub(crate) fn limit(text: Option<&str>) -> Result<u32, ApiError> {
    let Some(text) = text else {
        return Ok(DEFAULT_LIMIT);
    };

    whole_number(text)
        .filter(|limit| (1..=MAX_LIMIT).contains(limit))
        .ok_or_else(|| {
            ApiError::invalid(
                "limit",
                format!("limit must be a whole number from 1 to {MAX_LIMIT}"),
            )
        })
}

/// The sort key of the last row of a page, which a client gets as `next_cursor` and sends back
/// as `cursor`. Its text is the hex of one byte for the list and then the key, so a cursor of
/// another list does not parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cursor {
    /// `GET /v1/subnets`: the netuid.
    Subnet(NetUid),
    /// `GET /v1/validators`: the rank.
    Validator(u32),
    /// `GET /v1/subnets/{netuid}/stakes`: the stake, and the hotkey.
    SubnetStake(Alpha, Hotkey),
}

impl Cursor {
    /// The text a client sends back.
    pub(crate) fn encode(self) -> String {
        let mut bytes = Vec::with_capacity(41);
        match self {
            Cursor::Subnet(netuid) => {
                bytes.push(1);
                bytes.extend(netuid.get().to_be_bytes());
            }
            Cursor::Validator(rank) => {
                bytes.push(2);
                bytes.extend(rank.to_be_bytes());
            }
            Cursor::SubnetStake(stake, hotkey) => {
                bytes.push(3);
                bytes.extend(stake.get().to_be_bytes());
                bytes.extend(hotkey.bytes());
            }
        }

        bytes
            .iter()
            .flat_map(|byte| [byte >> 4, byte & 0x0f])
            .filter_map(|nibble| char::from_digit(u32::from(nibble), 16))
            .collect()
    }

    /// The cursor that `encode` gave `text` for. `None` for any other text.
    fn decode(text: &str) -> Option<Cursor> {
        let bytes = unhex(text)?;
        let (kind, key) = bytes.split_first()?;

        match kind {
            1 => Some(Cursor::Subnet(NetUid::new(u16::from_be_bytes(
                key.try_into().ok()?,
            )))),
            2 => Some(Cursor::Validator(u32::from_be_bytes(key.try_into().ok()?))),
            3 => {
                let (stake, hotkey) = key.split_at_checked(8)?;
                Some(Cursor::SubnetStake(
                    Alpha::new(u64::from_be_bytes(stake.try_into().ok()?)),
                    Hotkey::new(hotkey.try_into().ok()?),
                ))
            }
            _ => None,
        }
    }
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }

    text.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

/// The key the page comes after, from the `cursor` of the query. `key` takes the key out of a
/// cursor of this list, and gives `None` for a cursor of another one.
pub(crate) fn after<K>(
    text: Option<&str>,
    key: impl FnOnce(Cursor) -> Option<K>,
) -> Result<Option<K>, ApiError> {
    let Some(text) = text else {
        return Ok(None);
    };

    Cursor::decode(text)
        .and_then(key)
        .map(Some)
        .ok_or_else(|| ApiError::invalid("cursor", "cursor is not a next_cursor of this route"))
}

/// Splits `rows`, read with one row more than `limit`, into the page and its `next_cursor`. The
/// cursor is the key of the page's last row when a row follows it, and `None` otherwise.
pub(crate) fn split<R>(
    mut rows: Vec<R>,
    limit: u32,
    key: impl FnOnce(&R) -> Cursor,
) -> (Vec<R>, Option<String>) {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    if rows.len() <= limit {
        return (rows, None);
    }
    rows.truncate(limit);
    let next = rows.last().map(|row| key(row).encode());

    (rows, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_reads_back_from_its_text() {
        for cursor in [
            Cursor::Subnet(NetUid::new(0)),
            Cursor::Subnet(NetUid::new(u16::MAX)),
            Cursor::Validator(1),
            Cursor::Validator(u32::MAX),
            Cursor::SubnetStake(Alpha::new(u64::MAX), Hotkey::new([7; 32])),
        ] {
            assert_eq!(Cursor::decode(&cursor.encode()), Some(cursor));
        }
        assert_eq!(Cursor::Validator(258).encode(), "0200000102");
    }

    #[test]
    fn a_text_that_no_cursor_gives_does_not_parse() {
        for text in [
            "",
            "0",
            "zz",
            "02",
            "0200",
            "020000010200",
            "09000000",
            "é1",
        ] {
            assert_eq!(Cursor::decode(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_limit_is_100_by_default_and_from_1_to_1000() {
        assert_eq!(limit(None).unwrap(), 100);
        assert_eq!(limit(Some("1")).unwrap(), 1);
        assert_eq!(limit(Some("1000")).unwrap(), 1_000);
        for text in [
            "0",
            "1001",
            "-1",
            "+5",
            " 5",
            "1.5",
            "ten",
            "",
            "4294967296",
        ] {
            assert!(limit(Some(text)).is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_page_has_a_cursor_only_when_a_row_follows_it() {
        let key = |row: &u32| Cursor::Validator(*row);

        assert_eq!(
            split(vec![1, 2, 3], 2, key),
            (vec![1, 2], Some("0200000002".to_owned()))
        );
        assert_eq!(split(vec![1, 2], 2, key), (vec![1, 2], None));
        assert_eq!(split(Vec::new(), 2, key), (Vec::new(), None));
    }
}
