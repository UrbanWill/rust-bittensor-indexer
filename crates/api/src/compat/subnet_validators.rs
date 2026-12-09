//! `GET /subnets/{netuid}/validators`: every hotkey with stake on one subnet, from
//! `validator_subnet`, with its 30-day APY.

use super::yields::Yields;
use crate::amount::AmountString;
use crate::extract::ApiPath;
use crate::{ApiError, AppState};
use axum::Json;
use axum::extract::State;
use bt_domain::{Hotkey, NetUid};
use serde::Serialize;

/// One hotkey's stake on the subnet. Every key is always present.
#[derive(Debug, Serialize)]
pub struct SubnetValidatorDto {
    /// The hotkey, as an SS58 address with prefix 42.
    pub hotkey: Hotkey,
    /// The stake in raw alpha. At netuid 0 it is rao of TAO.
    pub stake: AmountString,
    /// The 30-day yield after the validator's take, as a fraction, so 0.59 means 59%. At netuid
    /// 0 it is the APR of the validator's root basket. `null` when there is not enough data.
    pub thirty_day_apy: Option<f64>,
    /// The 30-day yield before the take. `null` when there is not enough data, at a take of
    /// 100%, and always at netuid 0.
    pub thirty_day_apy_gross: Option<f64>,
}

pub(super) async fn list(
    ApiPath(netuid): ApiPath<NetUid>,
    State(s): State<AppState>,
) -> Result<Json<Vec<SubnetValidatorDto>>, ApiError> {
    let stakes = s.db.subnet_stakes(netuid).await?;
    let yields = Yields::of_subnet(&s.db, netuid, &stakes).await?;

    let rows = stakes.iter().map(|stake| {
        let apy = yields.apy(stake);
        SubnetValidatorDto {
            hotkey: stake.hotkey,
            stake: stake.alpha_stake.into(),
            thirty_day_apy: apy.net,
            thirty_day_apy_gross: apy.gross,
        }
    });

    Ok(Json(rows.collect()))
}
