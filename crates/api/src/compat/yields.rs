//! The 30-day APY of a stake row, which both stake routes serve.

use bt_domain::{
    Apy, BASKETS, Checkpoint, EPOCHS, EpochSums, EpochWindow, Hotkey, NetUid, RootWindow,
    Timestamp, epoch_apy, root_apr, window_secs,
};
use bt_store::{EpochSpan, Stake, Store, StoreError};
use std::collections::HashMap;

/// Whose stake rows an answer lists. A subnet's epochs lie together in the table and a hotkey's
/// do not, so the store sums each through an index of its own.
#[derive(Clone, Copy, Debug)]
pub enum StakesOf {
    /// Every hotkey's stake on one subnet.
    Subnet(NetUid),
    /// One hotkey's stake on every subnet.
    Hotkey(Hotkey),
}

/// What the APYs of one answer's stake rows are computed from.
#[derive(Default)]
pub(super) struct Yields {
    /// `None` when no row needs an epoch, and when the `epochs` job has never run.
    epochs: Option<Epochs>,
    /// The sums over each validator's snapshots in the 30 days before the `baskets` checkpoint.
    baskets: HashMap<Hotkey, RootWindow>,
}

struct Epochs {
    /// The `last_block_ts` of the `epochs` checkpoint, where every window ends.
    anchor: Timestamp,
    spans: HashMap<NetUid, EpochSpan>,
    /// The sums over the earning epochs of the 30 days before `anchor`. A stake with no earning
    /// epoch has no entry.
    earned: HashMap<(NetUid, Hotkey), EpochSums>,
}

impl Yields {
    /// Reads what the APYs of `stakes` need. The 30 days of an APY end at the chain time of the
    /// newest block its job has committed and not at the server's clock, so a job that lags
    /// still measures 30 days of its own rows.
    ///
    /// The root stakes and the others need different rows, and the two are read at the same
    /// time.
    pub(super) async fn read(
        db: &Store,
        of: StakesOf,
        stakes: &[Stake],
    ) -> Result<Yields, StoreError> {
        if stakes.is_empty() {
            return Ok(Yields::default());
        }
        let (on_root, on_subnets): (Vec<Stake>, Vec<Stake>) = stakes
            .iter()
            .partition(|stake| stake.netuid == NetUid::ROOT);
        let anchors = db.checkpoints().await?;
        let anchor = |job: &str| anchors.iter().find(|checkpoint| checkpoint.worker == job);

        let (epochs, baskets) = tokio::try_join!(
            Epochs::read(db, anchor(EPOCHS.0), of, &on_subnets),
            baskets(db, anchor(BASKETS.0), &on_root),
        )?;

        Ok(Yields { epochs, baskets })
    }

    /// The APY of one of the rows this was read for. On the root subnet, net is the root APR
    /// and gross is always `None`.
    pub(super) fn apy(&self, stake: &Stake) -> Apy {
        if stake.netuid == NetUid::ROOT {
            return Apy {
                net: self.baskets.get(&stake.hotkey).and_then(root_apr),
                gross: None,
            };
        }
        self.epoch_window(stake).map_or(
            Apy {
                net: None,
                gross: None,
            },
            |window| epoch_apy(&window),
        )
    }

    /// What the epoch APY of one of the rows this was read for is computed from. The row is not
    /// on the root subnet. `None` when the `epochs` job has never run.
    fn epoch_window(&self, stake: &Stake) -> Option<EpochWindow> {
        let epochs = self.epochs.as_ref()?;
        let span = epochs.spans.get(&stake.netuid);

        Some(EpochWindow {
            earned: epochs.earned.get(&(stake.netuid, stake.hotkey)).copied(),
            take: stake.take_fraction(),
            measurable: span.is_some_and(|span| span.measurable),
            window_secs: span
                .and_then(|span| span.first)
                .map_or(0, |first| window_secs(epochs.anchor, first)),
        })
    }
}

/// The epoch windows of the stakes that the answer of a stake route lists, without those on the
/// root subnet, read as the route reads them. `compat diff` looks among them for a window that
/// the squid's SQL fails on.
#[doc(hidden)]
pub async fn stake_epoch_windows(db: &Store, of: StakesOf) -> Result<Vec<EpochWindow>, StoreError> {
    let stakes = match of {
        StakesOf::Subnet(netuid) => db.subnet_stakes(netuid).await?,
        StakesOf::Hotkey(hotkey) => db.hotkey_stakes(hotkey).await?,
    };
    let yields = Yields::read(db, of, &stakes).await?;

    Ok(stakes
        .iter()
        .filter(|stake| stake.netuid != NetUid::ROOT)
        .filter_map(|stake| yields.epoch_window(stake))
        .collect())
}

impl Epochs {
    /// Reads the windows and the sums of `stakes`, none of which is on the root subnet, up to
    /// `anchor`, the `epochs` checkpoint. `None` when there is no stake, and when the job has
    /// never run.
    async fn read(
        db: &Store,
        anchor: Option<&Checkpoint>,
        of: StakesOf,
        stakes: &[Stake],
    ) -> Result<Option<Epochs>, StoreError> {
        let (Some(anchor), false) = (anchor, stakes.is_empty()) else {
            return Ok(None);
        };
        let mut netuids: Vec<NetUid> = stakes.iter().map(|stake| stake.netuid).collect();
        // A subnet's stakes all name its netuid.
        netuids.dedup();
        let earned = async {
            match of {
                StakesOf::Subnet(netuid) => db.subnet_epoch_sums(netuid, stakes, anchor).await,
                StakesOf::Hotkey(hotkey) => db.hotkey_epoch_sums(hotkey, stakes, anchor).await,
            }
        };

        let (spans, earned) = tokio::try_join!(db.epoch_spans(&netuids, anchor), earned)?;

        Ok(Some(Epochs {
            anchor: anchor.last_block_ts,
            spans: spans.into_iter().map(|span| (span.netuid, span)).collect(),
            earned: earned.into_iter().collect(),
        }))
    }
}

/// Reads the sums over the snapshots of each validator of `stakes`, all of which are on the root
/// subnet, up to `anchor`, the `baskets` checkpoint. Empty when there is no stake, and when the
/// job has never run.
async fn baskets(
    db: &Store,
    anchor: Option<&Checkpoint>,
    stakes: &[Stake],
) -> Result<HashMap<Hotkey, RootWindow>, StoreError> {
    let (Some(anchor), false) = (anchor, stakes.is_empty()) else {
        return Ok(HashMap::new());
    };
    let hotkeys: Vec<Hotkey> = stakes.iter().map(|stake| stake.hotkey).collect();

    Ok(db
        .root_windows(&hotkeys, anchor)
        .await?
        .into_iter()
        .collect())
}
