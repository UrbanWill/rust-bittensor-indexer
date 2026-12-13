//! The `subnet` rows: the newest registration of each netuid.

use crate::StoreError;
use crate::column::{block_from_column, block_to_column, subnet};
use crate::wrote;
use bt_domain::{BlockNumber, Epochs, NetUid, Registered, Timestamp};
use chrono::{DateTime, Utc};
use sqlx::PgTransaction;
use std::cmp::Reverse;
use std::collections::BTreeMap;

/// The `Registered` of a subnet row's `registered_block` and `seen_ts`. `None` when either is
/// `NULL`, as both are for a netuid with no row.
pub(crate) fn registered(
    registered_block: Option<i32>,
    seen_ts: Option<DateTime<Utc>>,
) -> Result<Option<Registered>, StoreError> {
    let (Some(block), Some(seen_ts)) = (registered_block, seen_ts) else {
        return Ok(None);
    };

    Ok(Some(Registered {
        block: block_from_column(subnet::REGISTERED_BLOCK, block)?,
        seen_ts: Timestamp(seen_ts),
    }))
}

/// A registration, and the block of the batch that reported it first.
#[derive(Clone, Copy)]
struct Seen {
    registered_block: BlockNumber,
    block: BlockNumber,
    ts: Timestamp,
}

impl Seen {
    /// A later registration is newer. Of two reports of one registration, the earlier block is.
    fn rank(&self) -> (BlockNumber, Reverse<BlockNumber>) {
        (self.registered_block, Reverse(self.block))
    }
}

/// Moves each netuid's row to the newest registration the batch reports, in the caller's
/// transaction. The caller commits.
///
/// A row moves only forward: to a later `registered_block`, or to an earlier block that reported
/// the same registration. A batch that is written twice, or after a newer one, changes nothing.
/// A netuid the batch does not report keeps its row, and so does every netuid at a block whose
/// spec does not declare the registrations.
pub async fn upsert_subnets(
    tx: &mut PgTransaction<'_>,
    batch: &[Epochs],
) -> Result<(), StoreError> {
    let newest = newest_registrations(batch);
    if newest.is_empty() {
        return Ok(());
    }
    let mut netuid = Vec::with_capacity(newest.len());
    let mut registered_block = Vec::with_capacity(newest.len());
    let mut seen_block = Vec::with_capacity(newest.len());
    let mut seen_ts: Vec<DateTime<Utc>> = Vec::with_capacity(newest.len());
    for (id, seen) in &newest {
        netuid.push(i32::from(id.get()));
        registered_block.push(block_to_column(
            subnet::REGISTERED_BLOCK,
            seen.registered_block,
        )?);
        seen_block.push(block_to_column(subnet::SEEN_BLOCK, seen.block)?);
        seen_ts.push(seen.ts.0);
    }

    // The join keeps a block that reports nothing new from locking every row. The `WHERE` of the
    // update holds the rule against a row another transaction moved in between.
    sqlx::query!(
        "INSERT INTO subnet (netuid, registered_block, seen_block, seen_ts) \
         SELECT new.netuid, new.registered_block, new.seen_block, new.seen_ts \
         FROM UNNEST($1::integer[], $2::integer[], $3::integer[], $4::timestamptz[]) \
             AS new(netuid, registered_block, seen_block, seen_ts) \
         LEFT JOIN subnet old ON old.netuid = new.netuid \
         WHERE old.netuid IS NULL \
             OR (old.registered_block, -old.seen_block) < (new.registered_block, -new.seen_block) \
         ON CONFLICT (netuid) DO UPDATE SET \
             registered_block = EXCLUDED.registered_block, \
             seen_block = EXCLUDED.seen_block, seen_ts = EXCLUDED.seen_ts \
         WHERE (subnet.registered_block, -subnet.seen_block) \
             < (EXCLUDED.registered_block, -EXCLUDED.seen_block)",
        &netuid,
        &registered_block,
        &seen_block,
        &seen_ts,
    )
    .execute(&mut **tx)
    .await
    .map(wrote("subnet"))?;

    Ok(())
}

/// `ON CONFLICT DO UPDATE` cannot touch one row twice, so a batch gives one registration per
/// netuid.
fn newest_registrations(batch: &[Epochs]) -> BTreeMap<NetUid, Seen> {
    let mut newest: BTreeMap<NetUid, Seen> = BTreeMap::new();
    for block in batch {
        for registration in block.registrations.present().into_iter().flatten() {
            let seen = Seen {
                registered_block: registration.registered_block,
                block: block.state.at.number,
                ts: block.state.ts,
            };
            newest
                .entry(registration.netuid)
                .and_modify(|held| {
                    if seen.rank() > held.rank() {
                        *held = seen;
                    }
                })
                .or_insert(seen);
        }
    }

    newest
}
