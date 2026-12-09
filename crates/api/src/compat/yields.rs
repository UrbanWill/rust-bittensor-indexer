//! The 30-day APY of a stake row, which both stake routes serve.

use crate::ApiError;
use bt_domain::{
    Apy, BASKETS, BasketPoint, Checkpoint, EPOCHS, EpochWindow, EpochYield, Hotkey, NetUid,
    Timestamp, epoch_apy, root_apr, window_secs,
};
use bt_store::{EpochSpan, Stake, Store, StoreError};
use std::collections::HashMap;

/// What the APYs of one answer's stake rows are computed from.
#[derive(Default)]
pub(super) struct Yields {
    /// `None` when no row needs an epoch, and when the `epochs` job has never run.
    epochs: Option<Epochs>,
    /// Each validator's snapshots in the 30 days before the `baskets` checkpoint, oldest first.
    baskets: HashMap<Hotkey, Vec<BasketPoint>>,
}

struct Epochs {
    /// The `last_block_ts` of the `epochs` checkpoint, where every window ends.
    anchor: Timestamp,
    spans: HashMap<NetUid, EpochSpan>,
    /// The epochs of the 30 days before `anchor`.
    earned: HashMap<(NetUid, Hotkey), Vec<EpochYield>>,
}

impl Yields {
    /// Reads what the APYs of `stakes` need, where `stakes` are the rows of `netuid`.
    pub(super) async fn of_subnet(
        db: &Store,
        netuid: NetUid,
        stakes: &[Stake],
    ) -> Result<Yields, ApiError> {
        if stakes.is_empty() {
            return Ok(Yields::default());
        }
        if netuid == NetUid::ROOT {
            let hotkeys: Vec<Hotkey> = stakes.iter().map(|stake| stake.hotkey).collect();
            return Ok(Yields {
                epochs: None,
                baskets: baskets(db, &hotkeys).await?,
            });
        }
        let Some(anchor) = anchor(db, EPOCHS.0).await? else {
            return Ok(Yields::default());
        };

        let spans = db.epoch_spans(&[netuid], &anchor).await?;
        let earned = db.subnet_epochs(netuid, &anchor).await?;
        let earned = earned
            .into_iter()
            .map(|(hotkey, epoch)| ((netuid, hotkey), epoch));

        Ok(Yields {
            epochs: Some(Epochs::new(anchor.last_block_ts, spans, earned)),
            baskets: HashMap::new(),
        })
    }

    /// Reads what the APYs of `stakes` need, where `stakes` are the rows of `hotkey`.
    pub(super) async fn of_hotkey(
        db: &Store,
        hotkey: Hotkey,
        stakes: &[Stake],
    ) -> Result<Yields, ApiError> {
        let netuids: Vec<NetUid> = stakes
            .iter()
            .map(|stake| stake.netuid)
            .filter(|&netuid| netuid != NetUid::ROOT)
            .collect();
        let has_root_stake = netuids.len() < stakes.len();

        let mut yields = Yields::default();
        if has_root_stake {
            yields.baskets = baskets(db, &[hotkey]).await?;
        }
        if !netuids.is_empty()
            && let Some(anchor) = anchor(db, EPOCHS.0).await?
        {
            let spans = db.epoch_spans(&netuids, &anchor).await?;
            let earned = db.hotkey_epochs(hotkey, &netuids, &anchor).await?;
            let earned = earned
                .into_iter()
                .map(|(netuid, epoch)| ((netuid, hotkey), epoch));
            yields.epochs = Some(Epochs::new(anchor.last_block_ts, spans, earned));
        }

        Ok(yields)
    }

    /// The APY of one of the rows this was read for. On the root subnet, net is the root APR
    /// and gross is always `None`.
    pub(super) fn apy(&self, stake: &Stake) -> Apy {
        if stake.netuid == NetUid::ROOT {
            let points = self.baskets.get(&stake.hotkey);
            return Apy {
                net: root_apr(points.map_or(&[], Vec::as_slice)),
                gross: None,
            };
        }
        let Some(epochs) = &self.epochs else {
            return Apy {
                net: None,
                gross: None,
            };
        };

        let span = epochs.spans.get(&stake.netuid);
        let earned = epochs.earned.get(&(stake.netuid, stake.hotkey));
        epoch_apy(&EpochWindow {
            yields: earned.map_or(&[], Vec::as_slice),
            take: f64::from(stake.take) / f64::from(u16::MAX),
            measurable: span.is_some_and(|span| span.measurable),
            window_secs: span
                .and_then(|span| span.first)
                .map_or(0, |first| window_secs(epochs.anchor, first)),
        })
    }
}

impl Epochs {
    fn new(
        anchor: Timestamp,
        spans: Vec<EpochSpan>,
        epochs: impl IntoIterator<Item = ((NetUid, Hotkey), EpochYield)>,
    ) -> Epochs {
        let mut earned: HashMap<_, Vec<_>> = HashMap::new();
        for (stake, epoch) in epochs {
            earned.entry(stake).or_default().push(epoch);
        }

        Epochs {
            anchor,
            spans: spans.into_iter().map(|span| (span.netuid, span)).collect(),
            earned,
        }
    }
}

/// Reads each hotkey's basket snapshots in the 30 days before the `baskets` checkpoint.
async fn baskets(
    db: &Store,
    hotkeys: &[Hotkey],
) -> Result<HashMap<Hotkey, Vec<BasketPoint>>, ApiError> {
    let Some(anchor) = anchor(db, BASKETS.0).await? else {
        return Ok(HashMap::new());
    };

    let mut baskets: HashMap<_, Vec<_>> = HashMap::new();
    for (hotkey, point) in db.basket_points(hotkeys, &anchor).await? {
        baskets.entry(hotkey).or_default().push(point);
    }

    Ok(baskets)
}

/// The newest block `worker` has committed. The 30 days of an APY end at its chain time and not
/// at the server's clock, so a job that lags still measures 30 days of its own rows. `None` for
/// a job that has never run.
async fn anchor(db: &Store, worker: &str) -> Result<Option<Checkpoint>, ApiError> {
    match db.checkpoint(worker).await {
        Ok(checkpoint) => Ok(Some(checkpoint)),
        Err(StoreError::NotFound) => Ok(None),
        Err(err) => Err(err.into()),
    }
}
