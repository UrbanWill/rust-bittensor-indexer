//! The `stake_yield` and `yield_span` rows: the sums behind the epoch APY of every stake, which
//! the `epochs` job keeps equal to the rows of the covered span.

use crate::StoreError;
use crate::column::block_from_column;
use crate::wrote;
use bt_domain::{JobName, JobStart, Registered, Span, Timestamp};
use chrono::{DateTime, Utc};
use sqlx::PgTransaction;

const START_BLOCK: &str = "checkpoint.start_block";
const REGISTERED_BLOCK: &str = "subnet.registered_block";

/// Brings `stake_yield` and `yield_span` up to the `epochs` checkpoint, in the caller's
/// transaction. The caller commits, and has moved the checkpoint to the batch's last block
/// before the call.
///
/// A subnet's sums change when the set of its epochs in the covered span changes: a new epoch
/// lands, an old one leaves the 30 days, the netuid is registered again, or the checkpoint
/// moves. The gross sums also change with a validator's take. The call finds each subnet whose
/// set differs from the one its sums were computed from, by the count of its epochs and the
/// times of the first and the last, and each subnet with a sum that used another take than
/// `validator` holds. It sums that subnet's dividends again. Any other subnet is not touched.
///
/// The job writes the dividends of an epoch with the epoch's `subnet_epoch` row, so a set of
/// epochs names its dividends. The result depends only on the rows the database holds, so a
/// second call changes nothing. With no `start_block_ts` in the checkpoint there is no span, and
/// the call writes nothing.
pub async fn refresh_stake_yields(tx: &mut PgTransaction<'_>) -> Result<(), StoreError> {
    let Some(history) = history(tx).await? else {
        return Ok(());
    };
    let bounds = bounds(tx, &history).await?;
    let stale = stale_subnets(tx, &bounds, history.last_block).await?;
    if stale.is_empty() {
        return Ok(());
    }
    // From its sixth run on a connection, the sums statement gets one plan for every subnet,
    // which expects a few rows. On the 598,000 rows of one subnet that plan sorted them on disk
    // and took 520 ms, against 305 ms with a plan made for the subnet.
    let caller_mode =
        sqlx::query_scalar!(r#"SELECT current_setting('plan_cache_mode') AS "mode!""#)
            .fetch_one(&mut **tx)
            .await?;
    sqlx::query!("SET LOCAL plan_cache_mode = force_custom_plan")
        .execute(&mut **tx)
        .await?;
    for subnet in stale {
        sum_again(tx, &subnet, history.last_block).await?;
        store_span(tx, &subnet).await?;
    }
    sqlx::query_scalar!(
        "SELECT set_config('plan_cache_mode', $1, true)",
        caller_mode
    )
    .fetch_one(&mut **tx)
    .await?;

    Ok(())
}

/// Where the history of the `epochs` job starts and ends.
struct History {
    start: JobStart,
    last_block: i32,
    last_block_ts: Timestamp,
}

async fn history(tx: &mut PgTransaction<'_>) -> Result<Option<History>, StoreError> {
    let row = sqlx::query!(
        "SELECT start_block, start_block_ts, last_block, last_block_ts \
         FROM checkpoint WHERE worker = $1",
        JobName::Epochs.as_str(),
    )
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let (Some(start_block_ts), Some(last_block_ts)) = (row.start_block_ts, row.last_block_ts)
    else {
        return Ok(None);
    };

    Ok(Some(History {
        start: JobStart {
            block: block_from_column(START_BLOCK, row.start_block)?,
            ts: Timestamp(start_block_ts),
        },
        last_block: row.last_block,
        last_block_ts: Timestamp(last_block_ts),
    }))
}

/// The rows of one subnet that a yield counts: those after `since`, from `from_block` on.
struct Bounds {
    netuid: i32,
    since: DateTime<Utc>,
    from_block: i32,
}

/// The bounds of every subnet with a stored registration, from `Span::covered`.
async fn bounds(tx: &mut PgTransaction<'_>, history: &History) -> Result<Vec<Bounds>, StoreError> {
    let rows = sqlx::query!("SELECT netuid, registered_block, seen_ts FROM subnet")
        .fetch_all(&mut **tx)
        .await?;

    rows.into_iter()
        .map(|r| {
            let registered = Registered {
                block: block_from_column(REGISTERED_BLOCK, r.registered_block)?,
                seen_ts: Timestamp(r.seen_ts),
            };
            let span = Span::covered(history.last_block_ts, history.start, Some(registered));
            Ok(Bounds {
                netuid: r.netuid,
                since: span.since.0,
                from_block: r.registered_block,
            })
        })
        .collect()
}

/// A subnet whose stored sums are not those of its rows: its bounds, and the epochs within
/// them up to the checkpoint.
struct Stale {
    netuid: i32,
    since: DateTime<Utc>,
    from_block: i32,
    epochs: i32,
    first_epoch_ts: Option<DateTime<Utc>>,
    last_epoch_ts: Option<DateTime<Utc>>,
}

/// Finds the subnets of `bounds` whose epochs up to `last_block` are not the epochs that
/// `yield_span` holds, and those with a sum that used another take than `validator` holds.
async fn stale_subnets(
    tx: &mut PgTransaction<'_>,
    bounds: &[Bounds],
    last_block: i32,
) -> Result<Vec<Stale>, StoreError> {
    let netuid: Vec<i32> = bounds.iter().map(|b| b.netuid).collect();
    let since: Vec<DateTime<Utc>> = bounds.iter().map(|b| b.since).collect();
    let from_block: Vec<i32> = bounds.iter().map(|b| b.from_block).collect();
    let rows = sqlx::query_as!(
        Stale,
        r#"SELECT b.netuid AS "netuid!", b.since AS "since!", b.from_block AS "from_block!",
               e.epochs AS "epochs!", e.first_epoch_ts, e.last_epoch_ts
           FROM UNNEST($1::integer[], $2::timestamptz[], $3::integer[])
               AS b(netuid, since, from_block)
           CROSS JOIN LATERAL (
               SELECT count(*)::integer AS epochs, min(e.ts) AS first_epoch_ts,
                   max(e.ts) AS last_epoch_ts
               FROM subnet_epoch e
               WHERE e.netuid = b.netuid AND e.ts > b.since
                   AND e.block_number >= b.from_block AND e.block_number <= $4
           ) e
           LEFT JOIN yield_span held ON held.netuid = b.netuid
           WHERE held.netuid IS NULL
               OR (held.epochs, held.first_epoch_ts, held.last_epoch_ts)
                   IS DISTINCT FROM (e.epochs, e.first_epoch_ts, e.last_epoch_ts)
               OR b.netuid IN (
                   SELECT y.netuid FROM stake_yield y
                   LEFT JOIN validator v ON v.hotkey = y.hotkey
                   WHERE y.take <> COALESCE(v.take, 0)
               )"#,
        &netuid,
        &since,
        &from_block,
        last_block,
    )
    .fetch_all(&mut **tx)
    .await?;

    Ok(rows)
}

/// Replaces the `stake_yield` rows of `subnet` with the sums over its dividends within its
/// bounds, up to `last_block`. The gross sum divides by the take that `validator` holds now,
/// or by 0 for a hotkey with no `validator` row.
async fn sum_again(
    tx: &mut PgTransaction<'_>,
    subnet: &Stale,
    last_block: i32,
) -> Result<(), StoreError> {
    sqlx::query!("DELETE FROM stake_yield WHERE netuid = $1", subnet.netuid)
        .execute(&mut **tx)
        .await?;
    sqlx::query!(
        "INSERT INTO stake_yield (netuid, hotkey, epochs, log_growth, log_growth_gross, take) \
         SELECT $1, e.hotkey, count(*)::integer, sum(ln(1 + y.net)), \
             sum(CASE WHEN t.take < 1 THEN ln(1 + y.net / (1 - t.take)) END), t.raw \
         FROM epoch_dividend e \
         LEFT JOIN validator v ON v.hotkey = e.hotkey \
         CROSS JOIN LATERAL ( \
             SELECT COALESCE(v.take, 0) AS raw, COALESCE(v.take, 0)::float8 / 65535 AS take \
         ) t \
         CROSS JOIN LATERAL ( \
             SELECT CASE WHEN e.stake_at_epoch > 0 \
                 THEN e.dividend::float8 / e.stake_at_epoch ELSE 0 END AS net \
         ) y \
         WHERE e.netuid = $1 AND e.ts > $2 AND e.block_number >= $3 AND e.block_number <= $4 \
         GROUP BY e.hotkey, t.raw",
        subnet.netuid,
        subnet.since,
        subnet.from_block,
        last_block,
    )
    .execute(&mut **tx)
    .await
    .map(wrote("stake_yield"))?;

    Ok(())
}

async fn store_span(tx: &mut PgTransaction<'_>, subnet: &Stale) -> Result<(), StoreError> {
    sqlx::query!(
        "INSERT INTO yield_span (netuid, epochs, first_epoch_ts, last_epoch_ts) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (netuid) DO UPDATE SET epochs = EXCLUDED.epochs, \
             first_epoch_ts = EXCLUDED.first_epoch_ts, last_epoch_ts = EXCLUDED.last_epoch_ts",
        subnet.netuid,
        subnet.epochs,
        subnet.first_epoch_ts,
        subnet.last_epoch_ts,
    )
    .execute(&mut **tx)
    .await?;

    Ok(())
}
