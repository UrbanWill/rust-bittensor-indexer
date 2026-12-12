//! The rows of the two stake routes: the stakes themselves, and the sums over the epochs and the
//! basket snapshots their APYs are computed from.

use crate::column::{
    account_from_column, amount_from_column, block_from_column, block_to_column, fit,
};
use crate::{Store, StoreError};
use bt_domain::{
    BlockNumber, Checkpoint, EpochSums, Hotkey, NetUid, Registered, RootWindow, Span, Timestamp,
};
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
const REGISTERED_BLOCK: &str = "subnet.registered_block";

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

/// The epochs of one subnet that a yield counts: those in `span`, from the subnet's registration
/// block on. The block bound keeps out the epochs of a subnet that held the netuid before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpochBounds {
    /// The subnet.
    pub netuid: NetUid,
    /// The span the indexer covers of the subnet, from `Span::covered`.
    pub span: Span,
    /// `subnet.registered_block` of the netuid.
    pub from_block: BlockNumber,
}

/// The upper bound of the rows a yield anchored at `anchor` is computed from. A job commits its
/// rows with its checkpoint, so a commit after `anchor` was read adds no row to them.
///
/// The bound is the block and not `anchor.last_block_ts`. With two bounds on `ts`, a generic
/// plan takes the range for 0.5% of a chunk and reads it through the `ts` index, which holds
/// every hotkey's rows.
fn last_block(anchor: &Checkpoint) -> Result<i32, StoreError> {
    block_to_column(LAST_BLOCK, anchor.last_block)
}

/// A list of bounds as one array per field, for `UNNEST`.
struct BoundCols {
    netuid: Vec<i32>,
    since: Vec<DateTime<Utc>>,
    from_block: Vec<i32>,
}

impl BoundCols {
    fn of(bounds: &[EpochBounds]) -> Result<BoundCols, StoreError> {
        Ok(BoundCols {
            netuid: bounds.iter().map(|b| i32::from(b.netuid.get())).collect(),
            since: bounds.iter().map(|b| b.span.since.0).collect(),
            from_block: bounds
                .iter()
                .map(|b| block_to_column(REGISTERED_BLOCK, b.from_block))
                .collect::<Result<_, _>>()?,
        })
    }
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

    /// Reads the registration of each of `netuids` that has a `subnet` row, in no order.
    pub async fn registrations(
        &self,
        netuids: &[NetUid],
    ) -> Result<Vec<(NetUid, Registered)>, StoreError> {
        let netuids: Vec<i32> = netuids.iter().map(|n| i32::from(n.get())).collect();
        let rows = sqlx::query!(
            "SELECT netuid, registered_block, seen_ts FROM subnet \
             WHERE netuid = ANY($1::integer[])",
            &netuids,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                let registered = Registered {
                    block: block_from_column(REGISTERED_BLOCK, r.registered_block)?,
                    seen_ts: Timestamp(r.seen_ts),
                };
                Ok((NetUid::new(fit(NETUID, r.netuid)?), registered))
            })
            .collect()
    }

    /// Reads which of the subnets of `bounds` are measurable: those whose epochs within their
    /// bounds, up to `anchor`, fall on at least 10 distinct times. `anchor` is the `epochs`
    /// checkpoint.
    pub async fn measurable_subnets(
        &self,
        bounds: &[EpochBounds],
        anchor: &Checkpoint,
    ) -> Result<Vec<NetUid>, StoreError> {
        let cols = BoundCols::of(bounds)?;
        // `count(DISTINCT ts)` reads every row of the span. This form stops at the tenth time.
        let rows = sqlx::query_scalar!(
            r#"SELECT b.netuid AS "netuid!"
               FROM UNNEST($1::integer[], $2::timestamptz[], $3::integer[])
                   AS b(netuid, since, from_block)
               WHERE (SELECT count(*) FROM (
                        SELECT DISTINCT e.ts FROM epoch_dividend e
                        WHERE e.netuid = b.netuid AND e.ts > b.since
                            AND e.block_number >= b.from_block AND e.block_number <= $4
                        ORDER BY e.ts DESC LIMIT 10
                    ) recent) >= 10"#,
            &cols.netuid,
            &cols.since,
            &cols.from_block,
            last_block(anchor)?,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|netuid| Ok(NetUid::new(fit(NETUID, netuid)?)))
            .collect()
    }

    /// Sums the earning epochs of each hotkey on the subnet of `bounds`, within those bounds
    /// and up to `anchor`, in no order. `anchor` is the `epochs` checkpoint, and `stakes` are the
    /// subnet's stakes, whose takes the gross sums divide by. A hotkey with no earning epoch has
    /// no row, and a hotkey that is not in `stakes` has no gross sum.
    ///
    /// The subnet's rows lie together in the table and are read through `(netuid, ts DESC)`. The
    /// takes are joined with a `LEFT JOIN` because an inner join lets the planner start from the
    /// stakes and read each hotkey through the primary key. On the 71,162 rows of the load
    /// test's largest subnet, that plan read 74,836 pages where this one reads 1,598.
    pub async fn subnet_epoch_sums(
        &self,
        bounds: &EpochBounds,
        stakes: &[Stake],
        anchor: &Checkpoint,
    ) -> Result<Vec<((NetUid, Hotkey), EpochSums)>, StoreError> {
        let netuid = bounds.netuid;
        let hotkeys: Vec<Vec<u8>> = stakes.iter().map(|s| s.hotkey.bytes().to_vec()).collect();
        let takes: Vec<f64> = stakes.iter().map(Stake::take_fraction).collect();
        let rows = sqlx::query!(
            r#"SELECT e.hotkey AS "hotkey!", count(*) AS "epochs!",
                   sum(ln(1 + y.net)) AS "log_growth!",
                   sum(CASE WHEN s.take < 1 THEN ln(1 + y.net / (1 - s.take)) END)
                       AS log_growth_gross
               FROM epoch_dividend e
               LEFT JOIN UNNEST($5::bytea[], $6::float8[]) AS s(hotkey, take)
                   ON s.hotkey = e.hotkey
               CROSS JOIN LATERAL (
                   SELECT CASE WHEN e.stake_at_epoch > 0
                       THEN e.dividend::float8 / e.stake_at_epoch ELSE 0 END AS net
               ) y
               WHERE e.netuid = $1 AND e.ts > $2 AND e.block_number >= $3
                   AND e.block_number <= $4 AND e.dividend > 0
               GROUP BY e.hotkey"#,
            i32::from(netuid.get()),
            bounds.span.since.0,
            block_to_column(REGISTERED_BLOCK, bounds.from_block)?,
            last_block(anchor)?,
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

    /// Sums the earning epochs of `hotkey` on each subnet of `bounds`, within that subnet's
    /// bounds and up to `anchor`, in no order. `anchor` is the `epochs` checkpoint, and `take` is
    /// the take of the hotkey's validator as a fraction of 1. A subnet with no earning epoch has
    /// no row.
    ///
    /// No index leads with `hotkey`. Each netuid's epochs are summed in a lateral subquery of
    /// its own, which reads them through the primary key, where `hotkey = $1` alone scans every
    /// chunk.
    pub async fn hotkey_epoch_sums(
        &self,
        hotkey: Hotkey,
        bounds: &[EpochBounds],
        take: f64,
        anchor: &Checkpoint,
    ) -> Result<Vec<((NetUid, Hotkey), EpochSums)>, StoreError> {
        let cols = BoundCols::of(bounds)?;
        let rows = sqlx::query!(
            r#"SELECT b.netuid AS "netuid!", s.epochs AS "epochs!",
                   s.log_growth AS "log_growth!", s.log_growth_gross
               FROM UNNEST($2::integer[], $3::timestamptz[], $4::integer[])
                   AS b(netuid, since, from_block)
               CROSS JOIN LATERAL (
                   SELECT count(*) AS epochs, sum(ln(1 + y.net)) AS log_growth,
                       sum(CASE WHEN $6::float8 < 1 THEN ln(1 + y.net / (1 - $6::float8)) END)
                           AS log_growth_gross
                   FROM epoch_dividend e
                   CROSS JOIN LATERAL (
                       SELECT CASE WHEN e.stake_at_epoch > 0
                           THEN e.dividend::float8 / e.stake_at_epoch ELSE 0 END AS net
                   ) y
                   WHERE e.netuid = b.netuid AND e.hotkey = $1 AND e.ts > b.since
                       AND e.block_number >= b.from_block AND e.block_number <= $5
                       AND e.dividend > 0
               ) s
               WHERE s.epochs > 0"#,
            hotkey.bytes().as_slice(),
            &cols.netuid,
            &cols.since,
            &cols.from_block,
            last_block(anchor)?,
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

    /// Sums the basket snapshots of each of `hotkeys` after `since` and up to `anchor`, in no
    /// order. `anchor` is the `baskets` checkpoint, and `since` is where the span the job covers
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
    ) -> Result<Vec<(Hotkey, RootWindow)>, StoreError> {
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
        .fetch_all(&self.pool)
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
