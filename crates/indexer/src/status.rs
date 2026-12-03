//! The `status` output.

use bt_domain::Head;
use chrono::{DateTime, Utc};

/// The one line `status` prints for the head, or the reason there is none.
pub fn format_status(head: Option<Head>, now: DateTime<Utc>) -> String {
    match head {
        Some(head) => {
            let age = now.signed_duration_since(head.ts.0).num_seconds().max(0);
            format!("HEAD {} finalized {age}s ago", head.number)
        }
        None => "no chain head yet, start `bt-indexer ingest`".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::{BlockNumber, Timestamp};
    use chrono::TimeZone;

    #[test]
    fn shows_the_head_and_its_age_in_whole_seconds() {
        let head = Head {
            number: BlockNumber::new(4_920_350),
            ts: Timestamp(Utc.timestamp_opt(1_739_482_836, 0).unwrap()),
        };
        let now = Utc.timestamp_opt(1_739_482_873, 900_000_000).unwrap();

        assert_eq!(
            format_status(Some(head), now),
            "HEAD 4920350 finalized 37s ago"
        );
    }

    #[test]
    fn says_so_when_no_head_was_written() {
        assert_eq!(
            format_status(None, Utc::now()),
            "no chain head yet, start `bt-indexer ingest`"
        );
    }
}
