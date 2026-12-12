//! The reads the API serves from. Each takes its connection through `Store::conn`, so that a
//! pool that stays busy and a database that gives no connection are two errors.

/// The rows of a list to read: the first `limit` rows after the key `after`, in the list's order.
/// `None` starts at the first row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Page<K> {
    /// The sort key of the row the page comes after.
    pub after: Option<K>,
    /// The most rows to read.
    pub limit: u32,
}

impl<K> Page<K> {
    /// The first `limit` rows of the list.
    pub const fn first(limit: u32) -> Page<K> {
        Page { after: None, limit }
    }
}

pub(crate) mod identities;
pub(crate) mod stake;
pub(crate) mod subnets;
pub(crate) mod validators;
