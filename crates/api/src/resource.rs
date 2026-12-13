//! What each data route answers with, and which jobs' rows it is computed from.

use crate::envelope::AsOf;
use bt_domain::{
    Alpha, BLOCK_SECS, BlockNumber, Checkpoint, Hotkey, JobName, NetUid, RaoSum, Timestamp,
};
use bt_store::Page;

/// One answer of a data route: the route, with the parameters that select its rows, which are
/// the path parameters, the page, and the filters. It is the key of the answer in the cache, and
/// it does not hold the route's path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Resource {
    /// A page of the subnets with a pool, each with its identity.
    Subnets(Page<NetUid>),
    /// One subnet.
    Subnet(NetUid),
    /// A page of the validators whose weighted stake is `min_stake` or more.
    Validators {
        /// The page, by rank.
        page: Page<u32>,
        /// The `min_stake_rao` of the request, and 0 without one.
        min_stake: RaoSum,
    },
    /// One validator.
    Validator(Hotkey),
    /// A page of the stakes on one subnet, by stake and then by hotkey.
    SubnetStakes(NetUid, Page<(Alpha, Hotkey)>),
    /// The stakes of one hotkey.
    HotkeyStakes(Hotkey),
}

impl Resource {
    /// The jobs whose rows the answer reads, each with its schedule. A commit of any of them can
    /// change the answer, and nothing else does.
    ///
    /// - A subnet row holds the pool from `prices` and the identity from `identities`. Its
    ///   day-ago row is bound by the registration in `subnet`, which `epochs` writes.
    /// - A stake row holds the stake and the take from `validators`. Off root, its value comes
    ///   from the price of `prices`, and its yield from the epoch sums of `epochs`. At netuid 0
    ///   the value is the stake, and the yield comes from the snapshots of `baskets`. The
    ///   stakes of a hotkey can hold both kinds of row.
    pub(crate) fn feeds(self) -> &'static [JobName] {
        use JobName::{Baskets, Epochs, Identities, Prices, Validators};
        match self {
            Self::Subnets(_) | Self::Subnet(_) => &[Prices, Epochs, Identities],
            Self::Validators { .. } | Self::Validator(_) => &[Validators],
            Self::SubnetStakes(netuid, _) if netuid == NetUid::ROOT => &[Validators, Baskets],
            Self::SubnetStakes(..) => &[Validators, Epochs, Prices],
            Self::HotkeyStakes(_) => &[Validators, Epochs, Baskets, Prices],
        }
    }

    /// The `as_of` of the answer that `checkpoints` gives: where each feeding job stands.
    pub(crate) fn as_of(self, checkpoints: &[Checkpoint]) -> AsOf {
        AsOf::of(self.feeds(), checkpoints)
    }

    /// The version of the answer that `checkpoints` gives, and the seconds from `now` for which
    /// that answer stays the newest: until the first of the feeding jobs is due to commit again,
    /// and one block time for a job with no row.
    pub(crate) fn freshness(self, checkpoints: &[Checkpoint], now: Timestamp) -> (Version, u64) {
        let rows = self.feeds().iter().map(|&job| {
            let row = checkpoints.iter().find(|cp| cp.job() == Some(job));
            (row, job.schedule())
        });
        let version = rows
            .clone()
            .map(|(row, _)| row.map(|cp| (cp.last_block, cp.updated_at)))
            .collect();
        let fresh_secs = rows
            .map(|(row, schedule)| {
                row.and_then(|cp| Some((cp.last_block, cp.last_block_ts?)))
                    .map_or(BLOCK_SECS, |(last, ts)| schedule.fresh_secs(last, ts, now))
            })
            .min()
            .unwrap_or(BLOCK_SECS);

        (Version(version), fresh_secs)
    }
}

/// Everything an answer was computed from: for each job of `Resource::feeds`, in that order, the
/// last block it committed and when it committed. `None` for a job with no checkpoint row.
///
/// The time is part of it because a block number comes back. `checkpoint set` moves a job to a
/// block it has committed before, over rows that differ from those it had then.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Version(Vec<Option<(BlockNumber, Timestamp)>>);
