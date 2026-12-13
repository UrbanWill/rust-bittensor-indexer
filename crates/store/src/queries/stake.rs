//! The rows of the two stake routes: the stakes with their subnet's price and what their epoch
//! APY is computed from, and the sums over the basket snapshots behind the root APR.

use crate::column::{
    account_from_column, alpha_from_column, block_from_column, block_to_column, fit,
    rao_from_column, take_from_column,
};
use crate::queries::Page;
use crate::{Store, StoreError};
use bt_domain::{
    Alpha, Checkpoint, EpochSums, EpochWindow, Hotkey, JobName, JobStart, NetUid, Rao, Registered,
    RootWindow, Span, Timestamp,
};
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::num::NonZeroU64;

const HOTKEY: &str = "validator_subnet.hotkey";
const NETUID: &str = "validator_subnet.netuid";
const ALPHA_STAKE: &str = "validator_subnet.alpha_stake";
const PRICE: &str = "subnet_price.price";
const TAKE: &str = "validator.take";
const SUBNET_EPOCHS: &str = "yield_span.epochs";
const EARNING_EPOCHS: &str = "stake_yield.epochs";
const BASKET_HOTKEY: &str = "basket_snapshot.hotkey";
const SNAPSHOTS: &str = "basket_snapshot.count";
const START_BLOCK: &str = "checkpoint.start_block";
const LAST_BLOCK: &str = "checkpoint.last_block";
const REGISTERED_BLOCK: &str = "subnet.registered_block";

/// One hotkey's stake on one subnet, with what its epoch APY is computed from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stake {
    /// The hotkey that holds the stake.
    pub hotkey: Hotkey,
    /// The subnet the stake is on.
    pub netuid: NetUid,
    /// The stake. On the root subnet it is TAO, which `Alpha::root_tao` gives.
    pub alpha_stake: Alpha,
    /// The subnet's price at the newest block in `subnet_price`, the rao one whole alpha costs.
    /// `None` when the subnet has no row at that block, as root never has.
    pub price: Option<Rao>,
    /// What the epoch APY of the stake is computed from, as the last commit of the `epochs` job
    /// left it. `None` while the span is unknown: the job has no checkpoint row or no
    /// `start_block_ts`, or the netuid has no `subnet` row, as root has none. Its gross sum is
    /// `None` when the sum used another take than the validator's take now, as between a commit
    /// of `validators` with a new take and the next commit of `epochs`.
    pub epochs: Option<EpochWindow>,
}

/// A stake row of either route, joined with the rows its epoch APY is computed from. Every
/// joined table is read in the stake's own statement, so the parts of one yield cannot straddle
/// a commit of the `epochs` job.
struct StakeRow {
    hotkey: Vec<u8>,
    netuid: i32,
    alpha_stake: i64,
    price: Option<i64>,
    take: i32,
    start_block: Option<i32>,
    start_block_ts: Option<DateTime<Utc>>,
    last_block_ts: Option<DateTime<Utc>>,
    registered_block: Option<i32>,
    seen_ts: Option<DateTime<Utc>>,
    subnet_epochs: i32,
    earning_epochs: Option<i32>,
    log_growth: Option<f64>,
    log_growth_gross: Option<f64>,
}

impl TryFrom<StakeRow> for Stake {
    type Error = StoreError;

    fn try_from(r: StakeRow) -> Result<Stake, StoreError> {
        let take = take_from_column(TAKE, r.take)?;
        let job = match (r.start_block, r.start_block_ts) {
            (Some(block), Some(ts)) => Some(JobStart {
                block: block_from_column(START_BLOCK, block)?,
                ts: Timestamp(ts),
            }),
            _ => None,
        };
        let registered = match (r.registered_block, r.seen_ts) {
            (Some(block), Some(seen_ts)) => Some(Registered {
                block: block_from_column(REGISTERED_BLOCK, block)?,
                seen_ts: Timestamp(seen_ts),
            }),
            _ => None,
        };
        let earned = match (r.earning_epochs, r.log_growth) {
            (Some(epochs), Some(log_growth)) => {
                let epochs: u64 = fit(EARNING_EPOCHS, epochs)?;
                Some(EpochSums {
                    epochs: fit::<NonZeroU64, _>(EARNING_EPOCHS, epochs)?,
                    log_growth,
                    log_growth_gross: r.log_growth_gross,
                })
            }
            _ => None,
        };
        let epochs = match (r.last_block_ts, job, registered) {
            (Some(anchor), Some(job), Some(registered)) => Some(EpochWindow {
                earned,
                take,
                subnet_epochs: fit(SUBNET_EPOCHS, r.subnet_epochs)?,
                window_secs: Span::covered(Timestamp(anchor), job, Some(registered)).secs(),
            }),
            _ => None,
        };

        Ok(Stake {
            hotkey: Hotkey::new(account_from_column(HOTKEY, &r.hotkey)?),
            netuid: NetUid::new(fit(NETUID, r.netuid)?),
            alpha_stake: alpha_from_column(ALPHA_STAKE, r.alpha_stake)?,
            price: r
                .price
                .map(|price| rao_from_column(PRICE, price))
                .transpose()?,
            epochs,
        })
    }
}

/// The upper bound of the snapshots a root APR anchored at `anchor` is computed from. The job
/// commits its rows with its checkpoint, so a commit after `anchor` was read adds no row to
/// them.
fn last_block(anchor: &Checkpoint) -> Result<i32, StoreError> {
    block_to_column(LAST_BLOCK, anchor.last_block)
}

impl Store {
    /// Reads the stakes on `netuid` of `page`, the largest first, and equal ones by
    /// hotkey. `page.after` is the stake and the hotkey of the row the page comes after.
    ///
    /// One statement reads the stake, the take, the subnet's price, and what the stake's epoch
    /// APY is computed from, each through a primary key or the `(netuid, alpha_stake DESC,
    /// hotkey)` index. The parts therefore cannot straddle a commit of the `validators` job or
    /// of the `epochs` job. Every row has the same price, so this order is also the order by
    /// value.
    ///
    /// The first page comes after a stake no row can exceed and a hotkey below every hotkey, so
    /// one statement with one plan reads every page from its place in the index.
    ///
    /// What every row of the subnet shares is read once, in `of_subnet`: the price, the `epochs`
    /// checkpoint, the registration, and the epochs of the span. Joined to each stake instead,
    /// the plan PostgreSQL keeps for every value from the sixth run of a prepared statement
    /// expects one stake, and reads the newest price again for each of them, 0.1 ms a row.
    pub async fn subnet_stakes(
        &self,
        netuid: NetUid,
        page: Page<(Alpha, Hotkey)>,
    ) -> Result<Vec<Stake>, StoreError> {
        let (after_stake, after_hotkey) = match page.after {
            Some((stake, hotkey)) => (
                i64::try_from(stake.get()).unwrap_or(i64::MAX),
                hotkey.bytes().to_vec(),
            ),
            None => (i64::MAX, Vec::new()),
        };
        let rows = sqlx::query_as!(
            StakeRow,
            r#"WITH tip AS (
                   SELECT ts FROM subnet_price ORDER BY ts DESC LIMIT 1
               ), of_subnet AS MATERIALIZED (
                   SELECT price.price, cp.start_block, cp.start_block_ts, cp.last_block_ts,
                       sn.registered_block, sn.seen_ts, span.epochs
                   FROM (SELECT) one
                   LEFT JOIN (
                       SELECT p.price FROM tip
                       CROSS JOIN LATERAL (
                           SELECT p.price FROM subnet_price p
                           WHERE p.netuid = $1 AND p.ts = tip.ts
                           ORDER BY p.ts DESC LIMIT 1
                       ) p
                   ) price ON true
                   LEFT JOIN checkpoint cp ON cp.worker = $2
                   LEFT JOIN subnet sn ON sn.netuid = $1
                   LEFT JOIN yield_span span ON span.netuid = $1
               )
               SELECT s.hotkey, s.netuid, s.alpha_stake, n.price AS "price?",
                   v.take,
                   n.start_block AS "start_block?", n.start_block_ts,
                   n.last_block_ts AS "last_block_ts?",
                   n.registered_block AS "registered_block?", n.seen_ts AS "seen_ts?",
                   COALESCE(n.epochs, 0) AS "subnet_epochs!",
                   y.epochs AS "earning_epochs?", y.log_growth AS "log_growth?",
                   CASE WHEN y.take = v.take THEN y.log_growth_gross END AS log_growth_gross
               FROM validator_subnet s
               CROSS JOIN of_subnet n
               JOIN validator v ON v.hotkey = s.hotkey
               LEFT JOIN stake_yield y ON y.netuid = s.netuid AND y.hotkey = s.hotkey
               WHERE s.netuid = $1
                   AND s.alpha_stake <= $3 AND (s.alpha_stake < $3 OR s.hotkey > $4)
               ORDER BY s.alpha_stake DESC, s.hotkey
               LIMIT $5"#,
            i32::from(netuid.get()),
            JobName::Epochs.as_str(),
            after_stake,
            after_hotkey,
            i64::from(page.limit),
        )
        .fetch_all(&mut *self.conn().await?)
        .await?;

        rows.into_iter().map(Stake::try_from).collect()
    }

    /// Reads the stakes of `hotkey`, by netuid. The caller orders them by value, which
    /// needs each subnet's price.
    ///
    /// One statement reads every part of a row, as in `subnet_stakes`. Each price is one row
    /// through the primary key of `subnet_price`.
    pub async fn hotkey_stakes(&self, hotkey: Hotkey) -> Result<Vec<Stake>, StoreError> {
        let rows = sqlx::query_as!(
            StakeRow,
            r#"WITH tip AS (
                   SELECT ts FROM subnet_price ORDER BY ts DESC LIMIT 1
               )
               SELECT s.hotkey, s.netuid, s.alpha_stake, price.price AS "price?",
                   v.take,
                   cp.start_block AS "start_block?", cp.start_block_ts,
                   cp.last_block_ts AS "last_block_ts?",
                   sn.registered_block AS "registered_block?", sn.seen_ts AS "seen_ts?",
                   COALESCE(span.epochs, 0) AS "subnet_epochs!",
                   y.epochs AS "earning_epochs?", y.log_growth AS "log_growth?",
                   CASE WHEN y.take = v.take THEN y.log_growth_gross END AS log_growth_gross
               FROM validator_subnet s
               LEFT JOIN tip ON true
               LEFT JOIN LATERAL (
                   SELECT p.price FROM subnet_price p
                   WHERE p.netuid = s.netuid AND p.ts = tip.ts
                   ORDER BY p.ts DESC LIMIT 1
               ) price ON true
               JOIN validator v ON v.hotkey = s.hotkey
               LEFT JOIN checkpoint cp ON cp.worker = $2
               LEFT JOIN subnet sn ON sn.netuid = s.netuid
               LEFT JOIN yield_span span ON span.netuid = s.netuid
               LEFT JOIN stake_yield y ON y.netuid = s.netuid AND y.hotkey = s.hotkey
               WHERE s.hotkey = $1
               ORDER BY s.netuid"#,
            hotkey.bytes().as_slice(),
            JobName::Epochs.as_str(),
        )
        .fetch_all(&mut *self.conn().await?)
        .await?;

        rows.into_iter().map(Stake::try_from).collect()
    }

    /// Sums the basket snapshots of each of `hotkeys` after `since` and up to `anchor`. `anchor` is the `baskets` checkpoint, and `since` is where the span the job covers
    /// starts. A hotkey with no snapshot gets a window of 0 snapshots.
    ///
    /// Each hotkey's snapshots are read through the primary key and sorted by time alone. One
    /// window over every hotkey's snapshots sorts them by hotkey first, and took a quarter
    /// longer on the 83,376 rows of the load test.
    ///
    /// The change of `rate_bits` is exact in `numeric` before it becomes a `float8`, because a
    /// `float8` holds only 53 of the 128 bits. `shares` goes through `bigint` where it fits.
    /// PostgreSQL converts a `numeric` to a `float8` through its text, and on those rows that
    /// took as long as the rest of the statement.
    pub async fn root_windows(
        &self,
        hotkeys: &[Hotkey],
        since: Timestamp,
        anchor: &Checkpoint,
    ) -> Result<HashMap<Hotkey, RootWindow>, StoreError> {
        let hotkeys: Vec<Vec<u8>> = hotkeys.iter().map(|h| h.bytes().to_vec()).collect();
        let rows = sqlx::query!(
            r#"SELECT h.hotkey AS "hotkey!", w.snapshots AS "snapshots!", w.priced AS "priced!",
                   w.max_price_step AS "max_price_step!", w.window_yield AS "window_yield!"
               FROM UNNEST($1::bytea[]) AS h(hotkey)
               CROSS JOIN LATERAL (
                   SELECT count(*) AS snapshots, count(price) AS priced,
                       COALESCE(max(GREATEST(price / prev_price, prev_price / price)), 1)
                           AS max_price_step,
                       COALESCE(sum(rate_delta * price), 0) AS window_yield
                   FROM (
                       SELECT price, LAG(price) OVER by_ts AS prev_price,
                           (rate_bits - LAG(rate_bits) OVER by_ts)::float8 / 4294967296
                               AS rate_delta
                       FROM (
                           SELECT s.ts, s.rate_bits,
                               NULLIF(s.nav_tao, 0)::float8 / NULLIF(
                                   CASE WHEN s.shares < 9223372036854775808
                                       THEN s.shares::bigint::float8
                                       ELSE s.shares::float8 END,
                                   0) AS price
                           FROM basket_snapshot s
                           WHERE s.hotkey = h.hotkey AND s.ts > $2 AND s.block_number <= $3
                       ) snapshot
                       WINDOW by_ts AS (ORDER BY ts)
                   ) step
               ) w"#,
            &hotkeys,
            since.0,
            last_block(anchor)?,
        )
        .fetch_all(&mut *self.conn().await?)
        .await?;

        rows.into_iter()
            .map(|r| {
                let window = RootWindow {
                    snapshots: fit(SNAPSHOTS, r.snapshots)?,
                    priced: fit(SNAPSHOTS, r.priced)?,
                    max_price_step: r.max_price_step,
                    window_yield: r.window_yield,
                };
                Ok((
                    Hotkey::new(account_from_column(BASKET_HOTKEY, &r.hotkey)?),
                    window,
                ))
            })
            .collect()
    }
}
