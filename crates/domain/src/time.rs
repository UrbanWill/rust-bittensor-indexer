//! Block timestamps.

use chrono::{DateTime, Utc};
use std::fmt;

/// The time a block was produced, from `Timestamp.Now`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub DateTime<Utc>);

impl fmt::Display for Timestamp {
    /// Prints RFC 3339 to the second, such as `2025-02-13T21:40:36Z`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.format("%Y-%m-%dT%H:%M:%SZ"))
    }
}

impl serde::Serialize for Timestamp {
    /// Writes the text of `Display`, such as `"2025-02-13T21:40:36Z"`.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}
