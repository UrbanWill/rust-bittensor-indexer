//! The rows of the two stake routes: the stakes themselves, and the sums over the epochs and the
//! basket snapshots their APYs are computed from. `compat diff` also reads when the epochs and
//! the snapshots near the start of a window were.

use crate::column::{account_from_column, amount_from_column, block_to_column, fit};
use crate::{Store, StoreError};
use bt_domain::{Checkpoint, EpochSums, Hotkey, NetUid, RootWindow, Timestamp, window_start};
use chrono::{DateTime, Utc};
use std::num::NonZeroU64;

const HOTKEY: &str = "validator_subnet.hotkey";
const NETUID: &str = "validator_subnet.netuid";
const ALPHA_STAKE: &str = "validator_subnet.alpha_stake";
const TAKE: &str = "validator.take";
const EPOCH_NETUID: &str = "epoch_dividend.netuid";
const EPOCH_HOTKEY: &str = "epoch_dividend.hotkey";
const EARNING_EPOCHS: &str = "epoch_dividend.count";
const BASKET_HOTKEY: &str = "basket_snapshot.hotkey";
const SNAPSHOTS: &str = "basket_snapshot.count";
const LAST_BLOCK: &str = "checkpoint.last_block";

/// One hotkey's stake on one subnet, with the take of its validator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stake {
    /// The hotkey that holds the stake.
    pub hotkey: Hotkey,
    /// The subnet the stake is on.
    pub netuid: NetUid,
    /// The stake in raw alpha. On the root subnet it is rao of TAO.
    pub alpha_stake: u64,
    /// The validator's take out of 65,535, or 0 for a hotkey with no `validator` row.
    pub take: u16,
}

impl Stake {
    /// The validator's take as a fraction of 1.
    pub fn take_fraction(&self) -> f64 {
        f64::from(self.take) / f64::from(u16::MAX)
    }
}

/// What a subnet's epochs say about the window an APY is measured over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpochSpan {
    /// The subnet.
    pub netuid: NetUid,
    /// Whether the subnet's rows in the 30 days before the anchor, from all hotkeys, fall on at
    /// least 10 distinct times.
    pub measurable: bool,
    /// The time of the subnet's earliest row, in those 30 days or before them. `None` for a
    /// subnet with no row up to the anchor.
    pub first: Option<Timestamp>,
}

/// The bounds of the rows an APY anchored at `anchor` is computed from: those after the returned
/// time, up to the returned block. A job commits its rows with its checkpoint, so a commit after
/// `anchor` was read adds no row to them.
///
/// The upper bound is the block and not `anchor.last_block_ts`. With two bounds on `ts`, a
/// generic plan takes the range for 0.5% of a chunk and reads it through the `ts` index, which
/// holds every hotkey's rows.
fn window(anchor: &Checkpoint) -> Result<(DateTime<Utc>, i32), StoreError> {
    let since = window_start(anchor.last_block_ts).0;

    Ok((since, block_to_column(LAST_BLOCK, anchor.last_block)?))
}

impl Store {
    /// Reads the stakes above 0 on `netuid`, the largest first, and equal ones by hotkey.
    ///
    /// The stake and the take come from one statement, so the pair cannot straddle a commit of
    /// the `validators` job.
    pub async fn subnet_stakes(&self, netuid: NetUid) -> Result<Vec<Stake>, StoreError> {
        let rows = sqlx::query!(
            r#"SELECT s.hotkey, s.alpha_stake, COALESCE(v.take, 0) AS "take!"
               FROM validator_subnet s LEFT JOIN validator v ON v.hotkey = s.hotkey
               WHERE s.netuid = $1 AND s.alpha_stake > 0
               ORDER BY s.alpha_stake DESC, s.hotkey"#,
            i32::from(netuid.get()),
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                Ok(Stake {
                    hotkey: Hotkey::new(account_from_column(HOTKEY, &r.hotkey)?),
                    netuid,
                    alpha_stake: amount_from_column(ALPHA_STAKE, r.alpha_stake)?,
                    take: fit(TAKE, r.take)?,
                })
            })
            .collect()
    }

    /// Reads the stakes above 0 of `hotkey`, the largest first, and equal ones by netuid.
    ///
    /// The stake and the take come from one statement, as in `subnet_stakes`.
    pub async fn hotkey_stakes(&self, hotkey: Hotkey) -> Result<Vec<Stake>, StoreError> {
        let rows = sqlx::query!(
            r#"SELECT s.netuid, s.alpha_stake, COALESCE(v.take, 0) AS "take!"
               FROM validator_subnet s LEFT JOIN validator v ON v.hotkey = s.hotkey
               WHERE s.hotkey = $1 AND s.alpha_stake > 0
               ORDER BY s.alpha_stake DESC, s.netuid"#,
            hotkey.bytes().as_slice(),
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                Ok(Stake {
                    hotkey,
                    netuid: NetUid::new(fit(NETUID, r.netuid)?),
                    alpha_stake: amount_from_column(ALPHA_STAKE, r.alpha_stake)?,
                    take: fit(TAKE, r.take)?,
                })
            })
            .collect()
    }

    /// Reads, for each of `netuids`, whether its epochs in the 30 days that end at `anchor`
    /// make it measurable, and when its first epoch was. `anchor` is the `epochs` checkpoint.
    pub async fn epoch_spans(
        &self,
        netuids: &[NetUid],
        anchor: &Checkpoint,
    ) -> Result<Vec<EpochSpan>, StoreError> {
        let netuids: Vec<i32> = netuids.iter().map(|n| i32::from(n.get())).collect();
        let (since, last_block) = window(anchor)?;
        // `count(DISTINCT ts)` reads every row of the window. This form stops at the tenth time.
        let rows = sqlx::query!(
            r#"SELECT n.netuid AS "netuid!",
                   (SELECT min(e.ts) FROM epoch_dividend e
                    WHERE e.netuid = n.netuid AND e.block_number <= $3) AS first,
                   (SELECT count(*) FROM (
                        SELECT DISTINCT e.ts FROM epoch_dividend e
                        WHERE e.netuid = n.netuid AND e.ts > $2 AND e.block_number <= $3
                        ORDER BY e.ts DESC LIMIT 10
                    ) recent) >= 10 AS "measurable!"
               FROM UNNEST($1::integer[]) AS n(netuid)"#,
            &netuids,
            since,
            last_block,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                Ok(EpochSpan {
                    netuid: NetUid::new(fit(NETUID, r.netuid)?),
                    measurable: r.measurable,
                    first: r.first.map(Timestamp),
                })
            })
            .collect()
    }

    /// Sums the earning epochs of each hotkey on `netuid` in the 30 days that end at `anchor`, in
    /// no order. `anchor` is the `epochs` checkpoint, and `stakes` are the subnet's stakes, whose
    /// takes the gross sums divide by. A hotkey with no earning epoch has no row, and a hotkey
    /// that is not in `stakes` has no gross sum.
    ///
    /// The subnet's rows lie together in the table and are read through `(netuid, ts DESC)`. The
    /// takes are joined with a `LEFT JOIN` because an inner join lets the planner start from the
    /// stakes and read each hotkey through the primary key. On the 71,162 rows of the load
    /// test's largest subnet, that plan read 74,836 pages where this one reads 1,598.
    pub async fn subnet_epoch_sums(
        &self,
        netuid: NetUid,
        stakes: &[Stake],
        anchor: &Checkpoint,
    ) -> Result<Vec<((NetUid, Hotkey), EpochSums)>, StoreError> {
        let hotkeys: Vec<Vec<u8>> = stakes.iter().map(|s| s.hotkey.bytes().to_vec()).collect();
        let takes: Vec<f64> = stakes.iter().map(Stake::take_fraction).collect();
        let (since, last_block) = window(anchor)?;
        let rows = sqlx::query!(
            r#"SELECT e.hotkey AS "hotkey!", count(*) AS "epochs!",
                   sum(ln(1 + y.net)) AS "log_growth!",
                   sum(CASE WHEN s.take < 1 THEN ln(1 + y.net / (1 - s.take)) END)
                       AS log_growth_gross
               FROM epoch_dividend e
               LEFT JOIN UNNEST($4::bytea[], $5::float8[]) AS s(hotkey, take)
                   ON s.hotkey = e.hotkey
               CROSS JOIN LATERAL (
                   SELECT CASE WHEN e.stake_at_epoch > 0
                       THEN e.dividend::float8 / e.stake_at_epoch ELSE 0 END AS net
               ) y
               WHERE e.netuid = $1 AND e.ts > $2 AND e.block_number <= $3 AND e.dividend > 0
               GROUP BY e.hotkey"#,
            i32::from(netuid.get()),
            since,
            last_block,
            &hotkeys,
            &takes,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                let hotkey = Hotkey::new(account_from_column(EPOCH_HOTKEY, &r.hotkey)?);
                let sums = epoch_sums(r.epochs, r.log_growth, r.log_growth_gross)?;
                Ok(((netuid, hotkey), sums))
            })
            .collect()
    }

    /// Sums the earning epochs of `hotkey` on each subnet of `stakes` in the 30 days that end at
    /// `anchor`, in no order. `anchor` is the `epochs` checkpoint, and `stakes` are the hotkey's
    /// stakes off the root subnet, which share the take of its validator. A subnet with no
    /// earning epoch has no row.
    ///
    /// No index leads with `hotkey`. Naming the netuids lets the read use the primary key, where
    /// `hotkey = $1` alone scans every chunk.
    pub async fn hotkey_epoch_sums(
        &self,
        hotkey: Hotkey,
        stakes: &[Stake],
        anchor: &Checkpoint,
    ) -> Result<Vec<((NetUid, Hotkey), EpochSums)>, StoreError> {
        let netuids: Vec<i32> = stakes.iter().map(|s| i32::from(s.netuid.get())).collect();
        let take = stakes.first().map_or(0.0, Stake::take_fraction);
        let (since, last_block) = window(anchor)?;
        let rows = sqlx::query!(
            r#"SELECT e.netuid AS "netuid!", count(*) AS "epochs!",
                   sum(ln(1 + y.net)) AS "log_growth!",
                   sum(CASE WHEN $5::float8 < 1 THEN ln(1 + y.net / (1 - $5::float8)) END)
                       AS log_growth_gross
               FROM epoch_dividend e
               CROSS JOIN LATERAL (
                   SELECT CASE WHEN e.stake_at_epoch > 0
                       THEN e.dividend::float8 / e.stake_at_epoch ELSE 0 END AS net
               ) y
               WHERE e.netuid = ANY($2) AND e.hotkey = $1 AND e.ts > $3 AND e.block_number <= $4
                   AND e.dividend > 0
               GROUP BY e.netuid"#,
            hotkey.bytes().as_slice(),
            &netuids,
            since,
            last_block,
            take,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                let netuid = NetUid::new(fit(EPOCH_NETUID, r.netuid)?);
                let sums = epoch_sums(r.epochs, r.log_growth, r.log_growth_gross)?;
                Ok(((netuid, hotkey), sums))
            })
            .collect()
    }

    /// Sums the basket snapshots of each of `hotkeys` in the 30 days that end at `anchor`, in no
    /// order. `anchor` is the `baskets` checkpoint. A hotkey with no snapshot gets a window of 0
    /// snapshots.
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
        anchor: &Checkpoint,
    ) -> Result<Vec<(Hotkey, RootWindow)>, StoreError> {
        let hotkeys: Vec<Vec<u8>> = hotkeys.iter().map(|h| h.bytes().to_vec()).collect();
        let (since, last_block) = window(anchor)?;
        let rows = sqlx::query!(
            r#"SELECT h.hotkey AS "hotkey!", w.snapshots AS "snapshots!", w.priced AS "priced!",
                   w.max_price_step AS "max_price_step!", w.span_secs AS "span_secs!",
                   w.window_yield AS "window_yield!"
               FROM UNNEST($1::bytea[]) AS h(hotkey)
               CROSS JOIN LATERAL (
                   SELECT count(*) AS snapshots, count(price) AS priced,
                       COALESCE(max(GREATEST(price / prev_price, prev_price / price)), 1)
                           AS max_price_step,
                       COALESCE(EXTRACT(EPOCH FROM max(ts) - min(ts))::float8, 0) AS span_secs,
                       COALESCE(sum(rate_delta * price), 0) AS window_yield
                   FROM (
                       SELECT ts, price, LAG(price) OVER by_ts AS prev_price,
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
            since,
            last_block,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                let window = RootWindow {
                    snapshots: fit(SNAPSHOTS, r.snapshots)?,
                    priced: fit(SNAPSHOTS, r.priced)?,
                    max_price_step: r.max_price_step,
                    span_secs: r.span_secs,
                    window_yield: r.window_yield,
                };
                Ok((
                    Hotkey::new(account_from_column(BASKET_HOTKEY, &r.hotkey)?),
                    window,
                ))
            })
            .collect()
    }

    /// Reads the `(netuid, hotkey, ts)` of every epoch from `from` to `to`, both inclusive, by
    /// time. `compat diff` reads the epochs near the start of a 30-day window with it, a range
    /// of seconds to minutes.
    pub async fn epoch_times(
        &self,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<(NetUid, Hotkey, Timestamp)>, StoreError> {
        let rows = sqlx::query!(
            "SELECT netuid, hotkey, ts FROM epoch_dividend WHERE ts BETWEEN $1 AND $2 \
             ORDER BY ts, netuid, hotkey",
            from.0,
            to.0,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                Ok((
                    NetUid::new(fit(EPOCH_NETUID, r.netuid)?),
                    Hotkey::new(account_from_column(EPOCH_HOTKEY, &r.hotkey)?),
                    Timestamp(r.ts),
                ))
            })
            .collect()
    }

    /// Reads the `(hotkey, ts)` of every basket snapshot from `from` to `to`, both inclusive, by
    /// time, for `compat diff` as `epoch_times`.
    pub async fn basket_times(
        &self,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<(Hotkey, Timestamp)>, StoreError> {
        let rows = sqlx::query!(
            "SELECT hotkey, ts FROM basket_snapshot WHERE ts BETWEEN $1 AND $2 \
             ORDER BY ts, hotkey",
            from.0,
            to.0,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                Ok((
                    Hotkey::new(account_from_column(BASKET_HOTKEY, &r.hotkey)?),
                    Timestamp(r.ts),
                ))
            })
            .collect()
    }
}

fn epoch_sums(
    epochs: i64,
    log_growth: f64,
    log_growth_gross: Option<f64>,
) -> Result<EpochSums, StoreError> {
    let epochs: u64 = fit(EARNING_EPOCHS, epochs)?;

    Ok(EpochSums {
        epochs: fit::<NonZeroU64, _>(EARNING_EPOCHS, epochs)?,
        log_growth,
        log_growth_gross,
    })
}
