//! The yield of a stake row, which both stake routes serve.

use crate::amount::AmountString;
use bt_domain::{
    Checkpoint, Hotkey, JobName, NetUid, RootWindow, Span, Yield, YieldKind, alpha_value,
    epoch_apy, root_apr,
};
use bt_store::{Stake, Store, StoreError};
use serde::Serialize;
use std::collections::HashMap;
use utoipa::ToSchema;

/// A stake's yield over the span of chain time the indexer covers. Every key is always present.
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct YieldDto {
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
pub(super) enum YieldKindDto {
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

/// The TAO value of a stake in rao: the stake itself at netuid 0, where it is TAO, and the
/// stake at its subnet's price on every other subnet. `None` when the subnet has no price.
pub(super) fn stake_value(stake: &Stake) -> Option<AmountString> {
    if stake.netuid == NetUid::ROOT {
        return Some(stake.alpha_stake.root_tao().into());
    }

    stake
        .price
        .map(|price| alpha_value(price, stake.alpha_stake).into())
}

/// What the root APRs of one answer's stake rows are computed from. The epoch APY of a subnet
/// stake needs no read here, because the stake row carries what it is computed from.
#[derive(Default)]
pub(super) struct Yields {
    /// `None` when no row is on the root subnet, and when the `baskets` job has committed no
    /// block.
    baskets: Option<Baskets>,
}

struct Baskets {
    /// The span the `baskets` job covers.
    span: Span,
    /// The sums over each validator's snapshots in `span`.
    windows: HashMap<Hotkey, RootWindow>,
}

impl Yields {
    /// Reads what the yields of `stakes` need beyond the rows themselves, which is the basket
    /// snapshots of the stakes on the root subnet. A span ends at the chain time of the newest
    /// block its job has committed and not at the server's clock, so a job that lags still
    /// measures its own rows.
    ///
    /// `checkpoints` are the rows that gave the answer its version, so the root APRs are
    /// computed at the `baskets` commit that the version names.
    pub(super) async fn read(
        db: &Store,
        checkpoints: &[Checkpoint],
        stakes: &[Stake],
    ) -> Result<Yields, StoreError> {
        let on_root: Vec<Hotkey> = stakes
            .iter()
            .filter(|stake| stake.netuid == NetUid::ROOT)
            .map(|stake| stake.hotkey)
            .collect();
        if on_root.is_empty() {
            return Ok(Yields::default());
        }
        let anchor = checkpoints
            .iter()
            .find(|checkpoint| checkpoint.job() == Some(JobName::Baskets));

        Ok(Yields {
            baskets: Baskets::read(db, anchor, &on_root).await?,
        })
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

        stake
            .epochs
            .map_or(Yield::unknown(YieldKind::Apy), |window| epoch_apy(&window))
    }
}

impl Baskets {
    /// Reads the sums over the snapshots of each of `hotkeys` in the span that ends at
    /// `anchor`, the `baskets` checkpoint. `None` when the job has committed no block.
    async fn read(
        db: &Store,
        anchor: Option<&Checkpoint>,
        hotkeys: &[Hotkey],
    ) -> Result<Option<Baskets>, StoreError> {
        let Some((anchor, job, until)) =
            anchor.and_then(|anchor| Some((anchor, anchor.start()?, anchor.last_block_ts?)))
        else {
            return Ok(None);
        };
        let span = Span::covered(until, job, None);
        let windows = db.root_windows(hotkeys, span.since, anchor).await?;

        Ok(Some(Baskets {
            span,
            windows: windows.into_iter().collect(),
        }))
    }
}
