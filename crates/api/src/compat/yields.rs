//! The yield of a stake row, which both stake routes serve.

use bt_domain::{
    BASKETS, Checkpoint, EPOCHS, EpochSums, EpochWindow, Hotkey, NetUid, RootWindow, Span, Yield,
    YieldKind, epoch_apy, root_apr,
};
use bt_store::{EpochBounds, Stake, Store, StoreError};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use utoipa::ToSchema;

/// A stake's yield over the span of chain time the indexer covers. Every key is always present.
#[derive(Debug, Serialize, ToSchema)]
pub struct YieldDto {
    /// How `net` and `gross` are annualized.
    pub kind: YieldKindDto,
    /// The yield after the validator's take, as a fraction, so 0.59 means 59%. `null` when
    /// `window_seconds` is under 7 days, and when the span holds too few points. 0 means the
    /// stake earned nothing.
    #[schema(required = true)]
    pub net: Option<f64>,
    /// The yield before the validator's take. `null` where `net` is, at a take of 100%, and
    /// always for an `apr`.
    #[schema(required = true)]
    pub gross: Option<f64>,
    /// The seconds the values are annualized over. The span ends at the newest block the job
    /// has indexed. It starts 30 days earlier, or where the indexer's history starts, or where
    /// the subnet was registered, whichever is latest.
    pub window_seconds: u64,
    /// The earning epochs of the stake in the span, for an `apy`. The basket snapshots of the
    /// validator in the span, for an `apr`.
    pub points: u64,
}

/// How a yield is annualized.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum YieldKindDto {
    /// Compounded per epoch, for a stake on a subnet.
    Apy,
    /// A simple rate with no compounding, for a stake at netuid 0.
    Apr,
}

impl From<Yield> for YieldDto {
    fn from(y: Yield) -> Self {
        YieldDto {
            kind: match y.kind {
                YieldKind::Apy => YieldKindDto::Apy,
                YieldKind::Apr => YieldKindDto::Apr,
            },
            net: y.net,
            gross: y.gross,
            window_seconds: y.window_secs,
            points: y.points,
        }
    }
}

/// Whose stake rows an answer lists. A subnet's epochs lie together in the table and a hotkey's
/// do not, so the store sums each through an index of its own.
#[derive(Clone, Copy, Debug)]
pub(crate) enum StakesOf {
    /// Every hotkey's stake on one subnet.
    Subnet(NetUid),
    /// One hotkey's stake on every subnet.
    Hotkey(Hotkey),
}

/// What the yields of one answer's stake rows are computed from.
#[derive(Default)]
pub(super) struct Yields {
    /// `None` when no row needs an epoch, and when the `epochs` job has committed no block.
    epochs: Option<Epochs>,
    /// `None` when no row is on the root subnet, and when the `baskets` job has committed no
    /// block.
    baskets: Option<Baskets>,
}

struct Epochs {
    /// The span and the first block of each subnet whose registration is stored.
    bounds: HashMap<NetUid, EpochBounds>,
    measurable: HashSet<NetUid>,
    /// The sums over the earning epochs within each subnet's bounds. A stake with no earning
    /// epoch has no entry.
    earned: HashMap<(NetUid, Hotkey), EpochSums>,
}

struct Baskets {
    /// The span the `baskets` job covers.
    span: Span,
    /// The sums over each validator's snapshots in `span`.
    windows: HashMap<Hotkey, RootWindow>,
}

impl Yields {
    /// Reads what the yields of `stakes` need. A span ends at the chain time of the newest block
    /// its job has committed and not at the server's clock, so a job that lags still measures
    /// its own rows.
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
            Baskets::read(db, anchor(BASKETS.0), &on_root),
        )?;

        Ok(Yields { epochs, baskets })
    }

    /// The yield of one of the rows this was read for: the root APR on the root subnet, and the
    /// epoch APY on every other. A row whose job has no history, or whose subnet has no stored
    /// registration, has no value over a span of 0.
    pub(super) fn of(&self, stake: &Stake) -> Yield {
        if stake.netuid == NetUid::ROOT {
            return self
                .baskets
                .as_ref()
                .and_then(|baskets| {
                    let window = baskets.windows.get(&stake.hotkey)?;
                    Some(root_apr(window, baskets.span.secs()))
                })
                .unwrap_or(Yield::unknown(YieldKind::Apr));
        }
        let window = self.epochs.as_ref().and_then(|epochs| {
            let bounds = epochs.bounds.get(&stake.netuid)?;
            Some(EpochWindow {
                earned: epochs.earned.get(&(stake.netuid, stake.hotkey)).copied(),
                take: stake.take_fraction(),
                measurable: epochs.measurable.contains(&stake.netuid),
                window_secs: bounds.span.secs(),
            })
        });

        window.map_or(Yield::unknown(YieldKind::Apy), |window| epoch_apy(&window))
    }
}

impl Epochs {
    /// Reads the bounds and the sums of `stakes`, none of which is on the root subnet, up to
    /// `anchor`, the `epochs` checkpoint. `None` when there is no stake, and when the job has
    /// committed no block.
    async fn read(
        db: &Store,
        anchor: Option<&Checkpoint>,
        of: StakesOf,
        stakes: &[Stake],
    ) -> Result<Option<Epochs>, StoreError> {
        let (Some(anchor), false) = (anchor, stakes.is_empty()) else {
            return Ok(None);
        };
        let Some(job) = anchor.start() else {
            return Ok(None);
        };
        let mut netuids: Vec<NetUid> = stakes.iter().map(|stake| stake.netuid).collect();
        // A subnet's stakes all name its netuid.
        netuids.dedup();
        let bounds: Vec<EpochBounds> = db
            .registrations(&netuids)
            .await?
            .into_iter()
            .map(|(netuid, registered)| EpochBounds {
                netuid,
                span: Span::covered(anchor.last_block_ts, job, Some(registered)),
                from_block: registered.block,
            })
            .collect();
        let earned = async {
            match of {
                StakesOf::Subnet(netuid) => match bounds.iter().find(|b| b.netuid == netuid) {
                    Some(subnet) => db.subnet_epoch_sums(subnet, stakes, anchor).await,
                    None => Ok(Vec::new()),
                },
                StakesOf::Hotkey(hotkey) => {
                    // A hotkey's stakes share the take of its validator.
                    let take = stakes.first().map_or(0.0, Stake::take_fraction);
                    db.hotkey_epoch_sums(hotkey, &bounds, take, anchor).await
                }
            }
        };

        let (measurable, earned) =
            tokio::try_join!(db.measurable_subnets(&bounds, anchor), earned)?;

        Ok(Some(Epochs {
            bounds: bounds.iter().map(|b| (b.netuid, *b)).collect(),
            measurable: measurable.into_iter().collect(),
            earned: earned.into_iter().collect(),
        }))
    }
}

impl Baskets {
    /// Reads the sums over the snapshots of each validator of `stakes`, all of which are on the
    /// root subnet, in the span that ends at `anchor`, the `baskets` checkpoint. `None` when
    /// there is no stake, and when the job has committed no block.
    async fn read(
        db: &Store,
        anchor: Option<&Checkpoint>,
        stakes: &[Stake],
    ) -> Result<Option<Baskets>, StoreError> {
        let (Some(anchor), false) = (anchor, stakes.is_empty()) else {
            return Ok(None);
        };
        let Some(job) = anchor.start() else {
            return Ok(None);
        };
        let span = Span::covered(anchor.last_block_ts, job, None);
        let hotkeys: Vec<Hotkey> = stakes.iter().map(|stake| stake.hotkey).collect();
        let windows = db.root_windows(&hotkeys, span.since, anchor).await?;

        Ok(Some(Baskets {
            span,
            windows: windows.into_iter().collect(),
        }))
    }
}
