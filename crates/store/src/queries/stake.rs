//! The rows of the two stake routes: the stakes themselves, and the epoch and basket rows their
//! APYs are computed from.

use crate::column::{
    account_from_column, amount_from_column, block_to_column, fit, i128_from_column,
};
use crate::{Store, StoreError};
use bt_domain::{BasketPoint, Checkpoint, EpochYield, Hotkey, NetUid, Timestamp, window_start};
use chrono::{DateTime, Utc};

const HOTKEY: &str = "validator_subnet.hotkey";
const NETUID: &str = "validator_subnet.netuid";
const ALPHA_STAKE: &str = "validator_subnet.alpha_stake";
const TAKE: &str = "validator.take";
const EPOCH_NETUID: &str = "epoch_dividend.netuid";
const EPOCH_HOTKEY: &str = "epoch_dividend.hotkey";
const DIVIDEND: &str = "epoch_dividend.dividend";
const STAKE_AT_EPOCH: &str = "epoch_dividend.stake_at_epoch";
const BASKET_HOTKEY: &str = "basket_snapshot.hotkey";
const RATE_BITS: &str = "basket_snapshot.rate_bits";
const SHARES: &str = "basket_snapshot.shares";
const NAV_TAO: &str = "basket_snapshot.nav_tao";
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

    /// Reads every hotkey's epochs on `netuid` in the 30 days that end at `anchor`, in no order.
    /// `anchor` is the `epochs` checkpoint.
    pub async fn subnet_epochs(
        &self,
        netuid: NetUid,
        anchor: &Checkpoint,
    ) -> Result<Vec<(Hotkey, EpochYield)>, StoreError> {
        let (since, last_block) = window(anchor)?;
        let rows = sqlx::query!(
            "SELECT hotkey, dividend, stake_at_epoch FROM epoch_dividend \
             WHERE netuid = $1 AND ts > $2 AND block_number <= $3",
            i32::from(netuid.get()),
            since,
            last_block,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                let hotkey = Hotkey::new(account_from_column(EPOCH_HOTKEY, &r.hotkey)?);
                let epoch = EpochYield {
                    dividend: amount_from_column(DIVIDEND, r.dividend)?,
                    stake_at_epoch: amount_from_column(STAKE_AT_EPOCH, r.stake_at_epoch)?,
                };
                Ok((hotkey, epoch))
            })
            .collect()
    }

    /// Reads the epochs of `hotkey` on each of `netuids` in the 30 days that end at `anchor`, in
    /// no order. `anchor` is the `epochs` checkpoint.
    ///
    /// No index leads with `hotkey`. Naming the netuids lets the read use the primary key, where
    /// `hotkey = $1` alone scans every chunk.
    pub async fn hotkey_epochs(
        &self,
        hotkey: Hotkey,
        netuids: &[NetUid],
        anchor: &Checkpoint,
    ) -> Result<Vec<(NetUid, EpochYield)>, StoreError> {
        let netuids: Vec<i32> = netuids.iter().map(|n| i32::from(n.get())).collect();
        let (since, last_block) = window(anchor)?;
        let rows = sqlx::query!(
            "SELECT netuid, dividend, stake_at_epoch FROM epoch_dividend \
             WHERE netuid = ANY($2) AND hotkey = $1 AND ts > $3 AND block_number <= $4",
            hotkey.bytes().as_slice(),
            &netuids,
            since,
            last_block,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                let epoch = EpochYield {
                    dividend: amount_from_column(DIVIDEND, r.dividend)?,
                    stake_at_epoch: amount_from_column(STAKE_AT_EPOCH, r.stake_at_epoch)?,
                };
                Ok((NetUid::new(fit(EPOCH_NETUID, r.netuid)?), epoch))
            })
            .collect()
    }

    /// Reads the basket snapshots of `hotkeys` in the 30 days that end at `anchor`, sorted by
    /// hotkey, then by time. `anchor` is the `baskets` checkpoint.
    pub async fn basket_points(
        &self,
        hotkeys: &[Hotkey],
        anchor: &Checkpoint,
    ) -> Result<Vec<(Hotkey, BasketPoint)>, StoreError> {
        let hotkeys: Vec<Vec<u8>> = hotkeys.iter().map(|h| h.bytes().to_vec()).collect();
        let (since, last_block) = window(anchor)?;
        let rows = sqlx::query!(
            "SELECT hotkey, ts, nav_tao, shares, rate_bits FROM basket_snapshot \
             WHERE hotkey = ANY($1) AND ts > $2 AND block_number <= $3 \
             ORDER BY hotkey, ts",
            &hotkeys,
            since,
            last_block,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                let point = BasketPoint {
                    ts: Timestamp(r.ts),
                    nav_tao: amount_from_column(NAV_TAO, r.nav_tao)?,
                    shares: fit(SHARES, i128_from_column(SHARES, &r.shares)?)?,
                    rate_bits: i128_from_column(RATE_BITS, &r.rate_bits)?,
                };
                Ok((
                    Hotkey::new(account_from_column(BASKET_HOTKEY, &r.hotkey)?),
                    point,
                ))
            })
            .collect()
    }
}
