//! Block timestamps.

use crate::ToF64;
use chrono::{DateTime, Utc};
use std::fmt;
use std::time::Duration;

/// The time a block was produced, from `Timestamp.Now`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub DateTime<Utc>);

impl Timestamp {
    /// The time from `earlier` to this one, or zero when `earlier` is not before it.
    pub fn since(self, earlier: Timestamp) -> Duration {
        self.0
            .signed_duration_since(earlier.0)
            .to_std()
            .unwrap_or_default()
    }

    /// The seconds since the Unix epoch, to the microsecond.
    pub fn unix_secs(self) -> f64 {
        self.0.timestamp_micros().to_f64() / 1e6
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at_ms(ms: i64) -> Timestamp {
        Timestamp(Utc.timestamp_millis_opt(ms).unwrap())
    }

    #[test]
    fn the_time_since_an_earlier_timestamp_keeps_its_milliseconds_and_never_goes_below_zero() {
        let earlier = at_ms(1_739_482_836_000);
        let later = at_ms(1_739_482_926_250);

        assert_eq!(later.since(earlier), Duration::from_millis(90_250));
        assert_eq!(earlier.since(later), Duration::ZERO);
        assert_eq!(later.since(later), Duration::ZERO);
    }

    #[test]
    fn a_timestamp_counts_the_seconds_since_the_unix_epoch_to_the_microsecond() {
        let ts = Timestamp(Utc.timestamp_opt(1_739_482_836, 250_000_000).unwrap());

        assert_eq!(ts.unix_secs(), 1_739_482_836.25);
        assert_eq!(at_ms(0).unix_secs(), 0.0);
    }
}
