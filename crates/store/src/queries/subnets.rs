//! The rows of `GET /v1/subnets`: each subnet's pool at the tip block and a day before it, from
//! `subnet_price`, with the subnet's identity, from `subnet_identity`.

use crate::column::{
    alpha_from_column, block_from_column, fit, rao_from_column, rao_sum_from_column,
};
use crate::queries::Page;
use crate::{Store, StoreError};
use bigdecimal::BigDecimal;
use bt_domain::{Alpha, BlockNumber, NetUid, Rao, RaoSum, SubnetIdentity, Timestamp};
use chrono::{DateTime, Utc};

const BLOCK_NUMBER: &str = "subnet_price.block_number";
const NETUID: &str = "subnet_price.netuid";
const PRICE: &str = "subnet_price.price";
const TAO_RESERVE: &str = "subnet_price.tao_reserve";
const ALPHA_RESERVE: &str = "subnet_price.alpha_reserve";
const ALPHA_OUT: &str = "subnet_price.alpha_out";
const LIFETIME_VOLUME: &str = "subnet_price.lifetime_volume";
const UPDATED_BLOCK: &str = "subnet_identity.updated_block";

/// One subnet's pool at one block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolRow {
    /// The subnet.
    pub netuid: NetUid,
    /// The block of the row.
    pub block: BlockNumber,
    /// The rao one whole alpha costs.
    pub price: Rao,
    /// The TAO reserve.
    pub tao_reserve: Rao,
    /// The alpha reserve.
    pub alpha_reserve: Alpha,
    /// The alpha held outside the pool.
    pub alpha_out: Alpha,
    /// The TAO that has traded through the subnet over its life.
    pub lifetime_volume: RaoSum,
}

/// One subnet with a pool at the tip block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubnetRow {
    /// The subnet's row at the tip block.
    pub pool: PoolRow,
    /// Its newest row from 26 to 24 hours before the tip that is not older than its
    /// registration.
    pub day_ago: Option<PoolRow>,
    /// The identity its owner set. `None` when the subnet has no `subnet_identity` row.
    pub identity: Option<IdentityRow>,
}

/// A subnet's `subnet_identity` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityRow {
    /// The block at which the identity last changed.
    pub updated_block: BlockNumber,
    /// The identity its owner set.
    pub identity: SubnetIdentity,
}

/// The subnets of one page, each with a pool at the newest block in `subnet_price`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubnetsAtTip {
    /// The block of the newest row.
    pub tip_block: BlockNumber,
    /// The time of the newest row.
    pub tip_ts: Timestamp,
    /// Each subnet with a row at the tip block, sorted by netuid.
    pub rows: Vec<SubnetRow>,
}

impl Store {
    /// Reads the pool of each subnet of `page` at the tip block and a day before it, with the
    /// subnet's identity. The subnets are in the order of their netuid, and `page.after` is the
    /// netuid the page comes after. `None` when the page has no subnet.
    ///
    /// One statement reads the tip and both sets of rows, so a commit of the `prices` job cannot
    /// fall between them. The day-ago window ends at the tip's time, not at the clock.
    ///
    /// A day-ago row counts only at or after the netuid's `subnet.registered_block`, so a subnet
    /// is never compared with the subnet that held its netuid before. A netuid with no `subnet`
    /// row has no day-ago row.
    pub async fn subnets_at_tip(
        &self,
        page: Page<NetUid>,
    ) -> Result<Option<SubnetsAtTip>, StoreError> {
        let after = page.after.map_or(-1, |netuid| i32::from(netuid.get()));

        // `DISTINCT ON (netuid)` over the window reads and sorts every row of those two hours.
        // The `d` subquery reads one row per subnet through the primary key.
        //
        // `c` is a lateral subquery too, and its `ORDER BY` keeps the planner from flattening it
        // into a join. A compressed chunk has no index on `ts`, so a join cannot probe it with
        // the tip's time, and reads every row of every chunk instead. As a subquery, `c` skips
        // the chunks that end before that time.
        //
        // `c` asks for the tip's time itself, which every row of a block shares. The planner
        // can count the rows of one time, so it reads them through the index on `ts` and sorts
        // them. It cannot count the rows of a range that starts at a time it does not know, and
        // for one it walks the whole primary key in the order of the netuid.
        let rows = sqlx::query_as!(
            SubnetRecord,
            r#"WITH tip AS (
                   SELECT ts, block_number FROM subnet_price ORDER BY ts DESC LIMIT 1
               )
               SELECT tip.ts AS "tip_ts!", tip.block_number AS "tip_block!",
                   c.netuid, c.price, c.tao_reserve, c.alpha_reserve, c.alpha_out,
                   c.lifetime_volume,
                   d.block_number AS "old_block?",
                   d.price AS "old_price?", d.tao_reserve AS "old_tao_reserve?",
                   d.alpha_reserve AS "old_alpha_reserve?", d.alpha_out AS "old_alpha_out?",
                   d.lifetime_volume AS "old_lifetime_volume?",
                   i.name, i.description, i.url, i.github_repo, i.discord, i.contact,
                   i.logo_url, i.additional, i.updated_block AS "updated_block?"
               FROM tip
               CROSS JOIN LATERAL (
                   SELECT s.netuid, s.price, s.tao_reserve, s.alpha_reserve, s.alpha_out,
                       s.lifetime_volume
                   FROM subnet_price s
                   WHERE s.ts = tip.ts
                       AND s.block_number = tip.block_number
                       AND s.netuid > $1
                   ORDER BY s.netuid
                   LIMIT $2
               ) c
               LEFT JOIN subnet r ON r.netuid = c.netuid
               LEFT JOIN subnet_identity i ON i.netuid = c.netuid
               LEFT JOIN LATERAL (
                   SELECT p.block_number, p.price, p.tao_reserve, p.alpha_reserve, p.alpha_out,
                       p.lifetime_volume
                   FROM subnet_price p
                   WHERE p.netuid = c.netuid
                       AND p.ts > tip.ts - INTERVAL '26 hours'
                       AND p.ts <= tip.ts - INTERVAL '24 hours'
                       AND p.block_number >= r.registered_block
                   ORDER BY p.ts DESC LIMIT 1
               ) d ON true
               ORDER BY c.netuid"#,
            after,
            i64::from(page.limit),
        )
        .fetch_all(&mut *self.conn().await?)
        .await?;

        subnets_from(rows)
    }
}

struct SubnetRecord {
    tip_ts: DateTime<Utc>,
    tip_block: i32,
    netuid: i32,
    price: i64,
    tao_reserve: i64,
    alpha_reserve: i64,
    alpha_out: i64,
    lifetime_volume: BigDecimal,
    old_block: Option<i32>,
    old_price: Option<i64>,
    old_tao_reserve: Option<i64>,
    old_alpha_reserve: Option<i64>,
    old_alpha_out: Option<i64>,
    old_lifetime_volume: Option<BigDecimal>,
    name: Option<String>,
    description: Option<String>,
    url: Option<String>,
    github_repo: Option<String>,
    discord: Option<String>,
    contact: Option<String>,
    logo_url: Option<String>,
    additional: Option<String>,
    updated_block: Option<i32>,
}

fn subnets_from(rows: Vec<SubnetRecord>) -> Result<Option<SubnetsAtTip>, StoreError> {
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let tip_block = block_from_column(BLOCK_NUMBER, first.tip_block)?;
    let tip_ts = Timestamp(first.tip_ts);

    let rows = rows
        .into_iter()
        .map(|r| {
            let netuid = NetUid::new(fit(NETUID, r.netuid)?);
            let pool = pool_row(
                netuid,
                tip_block,
                r.price,
                r.tao_reserve,
                r.alpha_reserve,
                r.alpha_out,
                &r.lifetime_volume,
            )?;
            let day_ago = match (
                r.old_block,
                r.old_price,
                r.old_tao_reserve,
                r.old_alpha_reserve,
                r.old_alpha_out,
                r.old_lifetime_volume,
            ) {
                (Some(block), Some(price), Some(tao), Some(alpha), Some(out), Some(volume)) => {
                    let block = block_from_column(BLOCK_NUMBER, block)?;
                    Some(pool_row(netuid, block, price, tao, alpha, out, &volume)?)
                }
                _ => None,
            };
            let identity = match r.updated_block {
                Some(updated) => Some(IdentityRow {
                    updated_block: block_from_column(UPDATED_BLOCK, updated)?,
                    identity: SubnetIdentity {
                        netuid,
                        name: r.name,
                        github_repo: r.github_repo,
                        contact: r.contact,
                        url: r.url,
                        discord: r.discord,
                        description: r.description,
                        logo_url: r.logo_url,
                        additional: r.additional,
                    },
                }),
                None => None,
            };
            Ok(SubnetRow {
                pool,
                day_ago,
                identity,
            })
        })
        .collect::<Result<_, StoreError>>()?;

    Ok(Some(SubnetsAtTip {
        tip_block,
        tip_ts,
        rows,
    }))
}

fn pool_row(
    netuid: NetUid,
    block: BlockNumber,
    price: i64,
    tao_reserve: i64,
    alpha_reserve: i64,
    alpha_out: i64,
    lifetime_volume: &BigDecimal,
) -> Result<PoolRow, StoreError> {
    Ok(PoolRow {
        netuid,
        block,
        price: rao_from_column(PRICE, price)?,
        tao_reserve: rao_from_column(TAO_RESERVE, tao_reserve)?,
        alpha_reserve: alpha_from_column(ALPHA_RESERVE, alpha_reserve)?,
        alpha_out: alpha_from_column(ALPHA_OUT, alpha_out)?,
        lifetime_volume: rao_sum_from_column(LIFETIME_VOLUME, lifetime_volume)?,
    })
}
