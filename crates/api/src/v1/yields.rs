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
    Apy,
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

pub(super) fn stake_value(stake: &Stake) -> Option<AmountString> {
    if stake.netuid == NetUid::ROOT {
        return Some(stake.alpha_stake.root_tao().into());
    }

    stake
        .price
        .map(|price| alpha_value(price, stake.alpha_stake).into())
}

#[derive(Default)]
pub(super) struct Yields {
    baskets: Option<Baskets>,
}

struct Baskets {
    span: Span,
    windows: HashMap<Hotkey, RootWindow>,
}

impl Yields {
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

        Ok(Some(Baskets { span, windows }))
    }
}
