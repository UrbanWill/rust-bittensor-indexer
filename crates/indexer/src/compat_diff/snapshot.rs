//! The routes read from a snapshot job, compared only while both sides serve the same snapshot.

use super::client::Body;
use super::compare::{Diff, Reply};
use super::{At, Outcome, RouteReport, Rows, Sides, compare};
use bt_domain::{BlockNumber, Schedule};
use bt_store::Store;
use std::fmt;
use std::time::Duration;
use tokio::time::Instant;

/// How often a closed window is checked again, about one block.
const POLL: Duration = Duration::from_secs(12);

/// Blocks past the snapshot before the window opens, by which the squid has the snapshot too.
const OPENS: u32 = 20;

/// Blocks past the snapshot after which the window closes, well before the next snapshot.
const CLOSES: u32 = 80;

/// A route whose rows come from one snapshot job.
pub struct SnapshotRoute {
    /// The route's name in the report.
    pub route: &'static str,
    /// The request path, without the leading slash.
    pub path: &'static str,
    /// Where the rows sit in the body.
    pub body: Body,
    /// The job whose checkpoint names the snapshot, and its schedule.
    pub job: (&'static str, Schedule),
    /// How the rows are compared.
    pub rows: Rows,
}

/// The snapshot `b` that both sides serve, while the job's checkpoint is at `b`, a block its
/// schedule selects, and the head is between `b + 20` and `b + 80`, both inclusive.
pub fn snapshot_window(
    schedule: Schedule,
    checkpoint: BlockNumber,
    head: BlockNumber,
) -> Option<BlockNumber> {
    let past = head.get().checked_sub(checkpoint.get())?;

    (schedule.selects(checkpoint) && (OPENS..=CLOSES).contains(&past)).then_some(checkpoint)
}

/// A job's checkpoint and the chain head, read together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    /// The job's `last_block`.
    pub checkpoint: BlockNumber,
    /// The finalized head.
    pub head: BlockNumber,
}

/// Why a route was not compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// The window stayed closed for the whole wait.
    Closed(Position),
    /// The checkpoint left the snapshot while the routes were fetched.
    Moved {
        /// The snapshot the window opened at.
        snapshot: BlockNumber,
        /// Where the checkpoint and the head were after the fetch.
        now: Position,
    },
}

impl fmt::Display for Skip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Skip::Closed(Position { checkpoint, head }) => write!(
                f,
                "no snapshot window, checkpoint at block {checkpoint}, head at block {head}"
            ),
            Skip::Moved {
                snapshot,
                now: Position { checkpoint, head },
            } => write!(
                f,
                "snapshot {snapshot} moved to block {checkpoint} during the fetch, head at block \
                 {head}"
            ),
        }
    }
}

/// Waits until `route`'s window opens, then fetches both sides at once and compares them, unless
/// the snapshot moved meanwhile. Waits no later than `deadline`.
pub async fn diff(
    store: &Store,
    sides: &Sides,
    route: &SnapshotRoute,
    deadline: Instant,
) -> anyhow::Result<RouteReport> {
    let (job, schedule) = route.job;
    let read = || position(store, job);
    let snapshot = match wait_for_window(schedule, deadline, read).await? {
        Ok(snapshot) => snapshot,
        Err(skip) => return Ok(skipped(route, skip)),
    };

    let (ours, theirs) = tokio::join!(
        sides.ours.rows(route.path, route.body),
        sides.squid.rows(route.path, route.body),
    );
    let now = position(store, job).await?;
    if now.checkpoint != snapshot {
        return Ok(skipped(route, Skip::Moved { snapshot, now }));
    }

    let (diffs, deviations) = match (ours, theirs) {
        (Ok(ours), Ok(theirs)) => compare(route.route, &ours, &theirs, &route.rows),
        (ours, theirs) => {
            let reply = |side: Result<_, Reply>| side.err().unwrap_or(Reply::Rows);
            let status = Diff::Status {
                route: route.route,
                key: String::new(),
                ours: reply(ours),
                theirs: reply(theirs),
            };
            (vec![status], Vec::new())
        }
    };

    Ok(RouteReport {
        route: route.route,
        outcome: Outcome::Compared {
            at: At::Snapshot(snapshot),
            diffs,
            deviations,
        },
    })
}

fn skipped(route: &SnapshotRoute, skip: Skip) -> RouteReport {
    RouteReport {
        route: route.route,
        outcome: Outcome::Skipped(skip),
    }
}

async fn position(store: &Store, job: &str) -> anyhow::Result<Position> {
    let checkpoint = store.checkpoint(job).await?.last_block;
    let head = store
        .chain_head()
        .await?
        .ok_or_else(|| anyhow::anyhow!("the chain head has not been written yet"))?
        .number;

    Ok(Position { checkpoint, head })
}

/// Reads the position with `read` every 12 s until the window opens, and the snapshot then, or
/// until `deadline`, and the skip then. With a deadline already past, reads once.
async fn wait_for_window<F, R>(
    schedule: Schedule,
    deadline: Instant,
    mut read: F,
) -> anyhow::Result<Result<BlockNumber, Skip>>
where
    F: FnMut() -> R,
    R: Future<Output = anyhow::Result<Position>>,
{
    loop {
        let at = read().await?;
        if let Some(snapshot) = snapshot_window(schedule, at.checkpoint, at.head) {
            return Ok(Ok(snapshot));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Err(Skip::Closed(at)));
        }
        tokio::time::sleep(left.min(POLL)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::VALIDATORS;

    const B: u32 = 9_491_300;

    fn window(checkpoint: u32, head: u32) -> Option<BlockNumber> {
        snapshot_window(
            VALIDATORS.1,
            BlockNumber::new(checkpoint),
            BlockNumber::new(head),
        )
    }

    #[test]
    fn snapshot_window_is_open_from_20_to_80_blocks_past_the_snapshot() {
        assert_eq!(window(B, B + 19), None);
        assert_eq!(window(B, B + 20), Some(BlockNumber::new(B)));
        assert_eq!(window(B, B + 80), Some(BlockNumber::new(B)));
        assert_eq!(window(B, B + 81), None);
    }

    #[test]
    fn snapshot_window_needs_a_snapshot_block_at_or_below_the_head() {
        assert_eq!(window(B + 1, B + 41), None);
        assert_eq!(window(B, B - 1), None);
    }

    fn at(checkpoint: u32, head: u32) -> Position {
        Position {
            checkpoint: BlockNumber::new(checkpoint),
            head: BlockNumber::new(head),
        }
    }

    /// A head that moves one block every 12 s from `B + start`, under a checkpoint at `B`.
    fn moving_head(start: u32) -> impl FnMut() -> std::future::Ready<anyhow::Result<Position>> {
        let began = Instant::now();
        move || {
            let blocks = u32::try_from(began.elapsed().as_secs() / 12).unwrap();
            std::future::ready(Ok(at(B, B + start + blocks)))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn wait_for_window_polls_until_the_window_opens() {
        let began = Instant::now();

        let found = wait_for_window(
            VALIDATORS.1,
            began + Duration::from_secs(540),
            moving_head(17),
        )
        .await
        .unwrap();

        assert_eq!(found, Ok(BlockNumber::new(B)));
        assert_eq!(began.elapsed(), Duration::from_secs(36));
    }

    #[tokio::test(start_paused = true)]
    async fn wait_for_window_skips_when_the_wait_runs_out() {
        let began = Instant::now();

        let found = wait_for_window(
            VALIDATORS.1,
            began + Duration::from_secs(30),
            moving_head(0),
        )
        .await
        .unwrap();

        assert_eq!(found, Err(Skip::Closed(at(B, B + 2))));
        assert_eq!(began.elapsed(), Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn wait_for_window_reads_once_without_a_wait() {
        let began = Instant::now();

        let found = wait_for_window(VALIDATORS.1, began, moving_head(90))
            .await
            .unwrap();

        assert_eq!(found, Err(Skip::Closed(at(B, B + 90))));
        assert_eq!(began.elapsed(), Duration::ZERO);
    }
}
