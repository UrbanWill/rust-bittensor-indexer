//! The `status` subcommand.

use crate::text::{age, compact, table, thousands};
use bt_domain::{BlockNumber, Checkpoint, Head, JobName, progress_of};
use bt_store::SchemaUse;
use chrono::{DateTime, Utc};
use std::pin::pin;
use std::time::Duration;

const WATCH_EVERY: Duration = Duration::from_secs(2);
const COLUMNS: usize = 9;
const HEADER: [&str; COLUMNS] = [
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
const NO_HEAD: &str = "no chain head yet, start `bt-indexer ingest`";
const NONE: &str = "-";
const DISABLED: &str = "disabled";

type Row = [String; COLUMNS];

/// Prints the status from the database alone. With `watch`, prints it again every `WATCH_EVERY`
/// until Ctrl-C.
pub(crate) async fn run(database_url: &str, watch: bool) -> anyhow::Result<()> {
    let store = crate::connect_one(database_url, "bt-indexer status", SchemaUse::Read).await?;
    let mut interrupted = pin!(tokio::signal::ctrl_c());
    loop {
        let head = store.chain_head().await?;
        let checkpoints = store.checkpoints().await?;
        let disabled = store.disabled_jobs().await?;
        println!("{}", render(&checkpoints, &disabled, head, Utc::now()));
        if !watch {
            return Ok(());
        }
        tokio::select! {
            () = tokio::time::sleep(WATCH_EVERY) => println!(),
            interrupted = &mut interrupted => return Ok(interrupted?),
        }
    }
}

/// The head with its age, then one row per job.
fn render(
    checkpoints: &[Checkpoint],
    disabled: &[JobName],
    head: Option<Head>,
    now: DateTime<Utc>,
) -> String {
    let Some(head) = head else {
        return NO_HEAD.to_owned();
    };
    let is_disabled = |worker: &str| disabled.iter().any(|off| off.as_str() == worker);
    let stored = checkpoints.iter().map(|cp| {
        let mut row = row(cp, head.number, now);
        if is_disabled(&cp.worker) {
            row[1] = DISABLED.to_owned();
        }
        row
    });
    let never_ran = JobName::ALL
        .into_iter()
        .map(JobName::as_str)
        .filter(|worker| is_disabled(worker))
        .filter(|worker| !checkpoints.iter().any(|cp| cp.worker == *worker))
        .map(|worker| {
            let mut row = [NONE; COLUMNS].map(str::to_owned);
            row[0] = worker.to_owned();
            row[1] = DISABLED.to_owned();
            row
        });
    let rows: Vec<Row> = stored.chain(never_ran).collect();

    format!(
        "HEAD {} finalized {}\n{}",
        thousands(head.number.get()),
        age(now, head.ts.0),
        table(HEADER, &rows)
    )
}

fn row(cp: &Checkpoint, head: BlockNumber, now: DateTime<Utc>) -> Row {
    let [mode, lag, done, eta] = match progress_of(cp, head) {
        Some(p) => [
            p.mode.to_string(),
            thousands(p.lag),
            format!("{:.1}%", p.percent_done),
            p.eta_secs().map_or_else(|| NONE.to_owned(), compact),
        ],
        None => [NONE; 4].map(str::to_owned),
    };

    [
        cp.worker.clone(),
        mode,
        thousands(cp.last_block.get()),
        thousands(head.get()),
        lag,
        done,
        format!("{:.1}/s", cp.blocks_per_sec),
        eta,
        age(now, cp.updated_at.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::Timestamp;
    use chrono::{Duration, TimeZone};

    const NOW_SECS: i64 = 1_739_482_836;

    fn now() -> DateTime<Utc> {
        Utc.timestamp_opt(NOW_SECS, 0).unwrap()
    }

    fn head(number: u32) -> Head {
        Head {
            number: BlockNumber::new(number),
            ts: Timestamp(now() - Duration::seconds(34)),
        }
    }

    fn checkpoint(
        worker: &str,
        (start, last): (u32, u32),
        blocks_per_sec: f32,
        committed_secs_ago: i64,
    ) -> Checkpoint {
        let ts = Timestamp(now());
        Checkpoint {
            worker: worker.to_owned(),
            start: None,
            start_block: BlockNumber::new(start),
            start_block_ts: None,
            last_block: BlockNumber::new(last),
            last_block_ts: Some(ts),
            target_block: Some(BlockNumber::new(last)),
            blocks_per_sec,
            updated_at: Timestamp(now() - Duration::seconds(committed_secs_ago)),
        }
    }

    #[test]
    fn renders_a_live_row_and_a_row_of_a_worker_without_a_schedule() {
        let checkpoints = [
            checkpoint("prices", (9_469_262, 9_491_343), 0.1, 4),
            checkpoint("newer-job", (9_260_462, 9_450_000), 21.9, 540),
        ];

        let table = render(&checkpoints, &[], Some(head(9_491_345)), now());

        assert_eq!(
            table,
            [
                "HEAD 9,491,345 finalized 34s ago",
                "WORKER     MODE  BLOCK      HEAD       LAG  DONE    RATE    ETA  COMMITTED",
                "prices     live  9,491,343  9,491,345  2    100.0%  0.1/s   -    4s ago",
                "newer-job  -     9,450,000  9,491,345  -    -       21.9/s  -    9m ago",
            ]
            .join("\n")
        );
    }

    #[test]
    fn renders_the_lag_percent_and_eta_of_a_backfill_row() {
        let checkpoints = [checkpoint("prices", (9_260_462, 9_450_000), 21.9, 1)];

        let table = render(&checkpoints, &[], Some(head(9_491_345)), now());

        assert_eq!(
            table,
            [
                "HEAD 9,491,345 finalized 34s ago",
                "WORKER  MODE      BLOCK      HEAD       LAG     DONE   RATE    ETA     COMMITTED",
                "prices  backfill  9,450,000  9,491,345  41,345  82.1%  21.9/s  31m28s  1s ago",
            ]
            .join("\n")
        );
    }

    #[test]
    fn a_disabled_job_shows_as_disabled_with_or_without_a_checkpoint() {
        let checkpoints = [
            checkpoint("epochs", (9_260_462, 9_450_000), 0.0, 540),
            checkpoint("prices", (9_469_262, 9_491_343), 0.1, 4),
        ];
        let disabled = [JobName::Baskets, JobName::Epochs];

        let table = render(&checkpoints, &disabled, Some(head(9_491_345)), now());

        assert_eq!(
            table,
            [
                "HEAD 9,491,345 finalized 34s ago",
                "WORKER   MODE      BLOCK      HEAD       LAG     DONE    RATE   ETA  COMMITTED",
                "epochs   disabled  9,450,000  9,491,345  41,345  82.1%   0.0/s  -    9m ago",
                "prices   live      9,491,343  9,491,345  2       100.0%  0.1/s  -    4s ago",
                "baskets  disabled  -          -          -       -       -      -    -",
            ]
            .join("\n")
        );
    }

    #[test]
    fn renders_the_head_and_the_header_when_no_job_has_a_checkpoint() {
        assert_eq!(
            render(&[], &[], Some(head(9_491_345)), now()),
            [
                "HEAD 9,491,345 finalized 34s ago",
                "WORKER  MODE  BLOCK  HEAD  LAG  DONE  RATE  ETA  COMMITTED",
            ]
            .join("\n")
        );
    }

    #[test]
    fn says_so_instead_of_a_table_when_no_head_was_written() {
        let checkpoints = [checkpoint("prices", (1, 2), 0.0, 0)];

        assert_eq!(
            render(&checkpoints, &[], None, now()),
            "no chain head yet, start `bt-indexer ingest`"
        );
    }
}
