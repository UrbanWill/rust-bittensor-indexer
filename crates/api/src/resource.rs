use crate::envelope::AsOf;
use bt_domain::{
    Alpha, BLOCK_SECS, BlockNumber, Checkpoint, Hotkey, JobName, NetUid, RaoSum, Timestamp,
};
use bt_store::Page;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Resource {
    Subnets(Page<NetUid>),
    Subnet(NetUid),
    Validators { page: Page<u32>, min_stake: RaoSum },
    Validator(Hotkey),
    SubnetStakes(NetUid, Page<(Alpha, Hotkey)>),
    HotkeyStakes(Hotkey),
}

impl Resource {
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

    pub(crate) fn as_of(self, checkpoints: &[Checkpoint]) -> AsOf {
        AsOf::of(self.feeds(), checkpoints)
    }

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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Version(Vec<Option<(BlockNumber, Timestamp)>>);
