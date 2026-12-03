//! The `status` output.

use bt_domain::{Checkpoint, Head};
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

/// The line `status` prints for one job, such as `prices live 9640000`.
pub fn format_checkpoint(cp: &Checkpoint) -> String {
    format!("{} {} {}", cp.worker, cp.mode, cp.last_block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::{BlockNumber, Mode, Timestamp};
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

    #[test]
    fn shows_each_job_with_its_mode_and_last_block() {
        let ts = Timestamp(Utc.timestamp_opt(1_739_482_836, 0).unwrap());
        let cp = |worker: &str, mode, last_block| Checkpoint {
            worker: worker.to_owned(),
            mode,
            start_block: BlockNumber::new(9_639_000),
            last_block: BlockNumber::new(last_block),
            last_block_ts: ts,
            target_block: BlockNumber::new(9_640_002),
            blocks_per_sec: 0.0,
            updated_at: ts,
        };

        assert_eq!(
            format_checkpoint(&cp("prices", Mode::Live, 9_640_000)),
            "prices live 9640000"
        );
        assert_eq!(
            format_checkpoint(&cp("validators", Mode::Backfill, 9_639_500)),
            "validators backfill 9639500"
        );
    }
}
