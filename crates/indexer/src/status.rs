//! The `status` table.

use bt_domain::{BlockNumber, Checkpoint, Head, progress, schedules};
use chrono::{DateTime, Utc};

const HEADER: [&str; 9] = [
    "WORKER",
    "MODE",
    "BLOCK",
    "HEAD",
    "LAG",
    "DONE",
    "RATE",
    "ETA",
    "COMMITTED",
];
const GAP: &str = "  ";
const NO_HEAD: &str = "no chain head yet, start `bt-indexer ingest`";
const NONE: &str = "-";

/// The table of every job, or the reason there is none without a head. A job whose worker the
/// schedule table lacks has no lag, percent done, or ETA, so those cells print `-`.
pub fn render(checkpoints: &[Checkpoint], head: Option<Head>, now: DateTime<Utc>) -> String {
    let Some(head) = head else {
        return NO_HEAD.to_owned();
    };
    let rows: Vec<[String; 9]> = checkpoints
        .iter()
        .map(|cp| row(cp, head.number, now))
        .collect();

    table(&rows)
}

fn row(cp: &Checkpoint, head: BlockNumber, now: DateTime<Utc>) -> [String; 9] {
    let schedule = schedules()
        .into_iter()
        .find_map(|(name, schedule)| (name == cp.worker).then_some(schedule));
    let measured = schedule.map(|schedule| progress(cp, schedule, head));
    let lag = measured.map_or_else(|| NONE.to_owned(), |p| thousands(p.lag));
    let done = measured.map_or_else(|| NONE.to_owned(), |p| format!("{:.1}%", p.percent_done));
    let eta = measured
        .and_then(|p| p.eta_secs())
        .map_or_else(|| NONE.to_owned(), compact);

    [
        cp.worker.clone(),
        cp.mode.to_string(),
        thousands(cp.last_block.get()),
        thousands(head.get()),
        lag,
        done,
        format!("{:.1}/s", cp.blocks_per_sec),
        eta,
        age(now, cp.updated_at.0),
    ]
}

fn table(rows: &[[String; 9]]) -> String {
    let header = HEADER.map(str::to_owned);
    let widths = std::iter::once(&header)
        .chain(rows)
        .fold([0; 9], |mut widths, row| {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(cell.chars().count());
            }
            widths
        });

    std::iter::once(&header)
        .chain(rows)
        .map(|row| {
            let line: Vec<String> = row
                .iter()
                .zip(widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect();
            line.join(GAP).trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `9491343` as `9,491,343`.
fn thousands(n: u32) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len.saturating_add(len / 3));
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && len.saturating_sub(i) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A span of seconds as its two largest units: `45s`, `31m28s`, `2h05m`, `3d04h`.
fn compact(secs: u64) -> String {
    let (minutes, s) = (secs / 60, secs % 60);
    let (hours, m) = (minutes / 60, minutes % 60);
    let (days, h) = (hours / 24, hours % 24);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{s}s"),
        (0, 0, _) => format!("{minutes}m{s:02}s"),
        (0, _, _) => format!("{hours}h{m:02}m"),
        _ => format!("{days}d{h:02}h"),
    }
}

/// How long before `now` something happened, in its largest unit: `4s ago`, `9m ago`, `3h ago`,
/// `2d ago`. A time ahead of `now` reads as `0s ago`.
fn age(now: DateTime<Utc>, then: DateTime<Utc>) -> String {
    let secs = u64::try_from(now.signed_duration_since(then).num_seconds()).unwrap_or(0);
    let (value, unit) = match secs {
        0..60 => (secs, 's'),
        60..3_600 => (secs / 60, 'm'),
        3_600..86_400 => (secs / 3_600, 'h'),
        _ => (secs / 86_400, 'd'),
    };
    format!("{value}{unit} ago")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::{Mode, Timestamp};
    use chrono::{Duration, TimeZone};

    const NOW_SECS: i64 = 1_739_482_836;

    fn now() -> DateTime<Utc> {
        Utc.timestamp_opt(NOW_SECS, 0).unwrap()
    }

    fn head(number: u32) -> Head {
        Head {
            number: BlockNumber::new(number),
            ts: Timestamp(now()),
        }
    }

    fn checkpoint(
        worker: &str,
        mode: Mode,
        (start, last): (u32, u32),
        blocks_per_sec: f32,
        committed_secs_ago: i64,
    ) -> Checkpoint {
        let ts = Timestamp(now());
        Checkpoint {
            worker: worker.to_owned(),
            mode,
            start_block: BlockNumber::new(start),
            last_block: BlockNumber::new(last),
            last_block_ts: ts,
            target_block: BlockNumber::new(last),
            blocks_per_sec,
            updated_at: Timestamp(now() - Duration::seconds(committed_secs_ago)),
        }
    }

    #[test]
    fn renders_a_live_row_and_a_row_of_a_worker_without_a_schedule() {
        let checkpoints = [
            checkpoint("prices", Mode::Live, (9_469_262, 9_491_343), 0.1, 4),
            checkpoint(
                "newer-job",
                Mode::Backfill,
                (9_260_462, 9_450_000),
                21.9,
                540,
            ),
        ];

        let table = render(&checkpoints, Some(head(9_491_345)), now());

        assert_eq!(
            table,
            [
                "WORKER     MODE      BLOCK      HEAD       LAG  DONE    RATE    ETA  COMMITTED",
                "prices     live      9,491,343  9,491,345  2    100.0%  0.1/s   -    4s ago",
                "newer-job  backfill  9,450,000  9,491,345  -    -       21.9/s  -    9m ago",
            ]
            .join("\n")
        );
    }

    #[test]
    fn renders_the_lag_percent_and_eta_of_a_backfill_row() {
        let checkpoints = [checkpoint(
            "prices",
            Mode::Backfill,
            (9_260_462, 9_450_000),
            21.9,
            1,
        )];

        let table = render(&checkpoints, Some(head(9_491_345)), now());

        assert_eq!(
            table,
            [
                "WORKER  MODE      BLOCK      HEAD       LAG     DONE   RATE    ETA     COMMITTED",
                "prices  backfill  9,450,000  9,491,345  41,345  82.1%  21.9/s  31m28s  1s ago",
            ]
            .join("\n")
        );
    }

    #[test]
    fn renders_only_the_header_when_no_job_has_a_checkpoint() {
        assert_eq!(
            render(&[], Some(head(9_491_345)), now()),
            "WORKER  MODE  BLOCK  HEAD  LAG  DONE  RATE  ETA  COMMITTED"
        );
    }

    #[test]
    fn says_so_instead_of_a_table_when_no_head_was_written() {
        let checkpoints = [checkpoint("prices", Mode::Live, (1, 2), 0.0, 0)];

        assert_eq!(
            render(&checkpoints, None, now()),
            "no chain head yet, start `bt-indexer ingest`"
        );
    }

    #[test]
    fn groups_digits_in_threes() {
        for (n, text) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1,000"),
            (41_345, "41,345"),
            (9_491_343, "9,491,343"),
            (100_000, "100,000"),
            (u32::MAX, "4,294,967,295"),
        ] {
            assert_eq!(thousands(n), text);
        }
    }

    #[test]
    fn shows_a_duration_in_its_two_largest_units() {
        for (secs, text) in [
            (0, "0s"),
            (45, "45s"),
            (60, "1m00s"),
            (1_888, "31m28s"),
            (3_599, "59m59s"),
            (3_600, "1h00m"),
            (7_500, "2h05m"),
            (86_399, "23h59m"),
            (86_400, "1d00h"),
            (273_600, "3d04h"),
        ] {
            assert_eq!(compact(secs), text, "{secs}s");
        }
    }

    #[test]
    fn shows_an_age_in_its_largest_unit() {
        let ago = |secs| age(now(), now() - Duration::seconds(secs));

        for (secs, text) in [
            (0, "0s ago"),
            (4, "4s ago"),
            (59, "59s ago"),
            (60, "1m ago"),
            (540, "9m ago"),
            (3_599, "59m ago"),
            (3_600, "1h ago"),
            (86_399, "23h ago"),
            (86_400, "1d ago"),
            (172_800, "2d ago"),
        ] {
            assert_eq!(ago(secs), text, "{secs}s");
        }
    }

    #[test]
    fn a_commit_ahead_of_the_clock_reads_as_just_now() {
        assert_eq!(age(now(), now() + Duration::seconds(3)), "0s ago");
    }
}
