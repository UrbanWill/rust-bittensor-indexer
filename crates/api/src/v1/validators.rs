//! `GET /v1/validators`: every validator with stake, ranked by its `global_weighted_stake`.

use crate::amount::AmountString;
use crate::envelope::List;
use crate::error::Problem;
use crate::resource::Resource;
use crate::respond::{Asked, answer};
use crate::{ApiError, AppState};
use axum::extract::State;
use axum::response::Response;
use bt_domain::{Hotkey, ValidatorRow};
use serde::Serialize;
use utoipa::ToSchema;

/// One validator. Every key is always present.
#[derive(Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct ValidatorDto {
    /// The hotkey, as an SS58 address with prefix 42.
    #[schema(value_type = String)]
    pub hotkey: Hotkey,
    /// The identity name of the hotkey's owner. `null` with no owner, no identity, or an empty
    /// name.
    #[schema(required = true)]
    pub name: Option<String>,
    /// The TAO value of the hotkey's stake over every subnet, in rao.
    pub global_weighted_stake: AmountString,
    /// The number of coldkeys that stake to the hotkey.
    pub global_nominators: u32,
    /// The number of subnets where the hotkey earned dividends in the last epoch.
    pub active_subnets: u32,
    /// The position from 1 by `global_weighted_stake`, largest first, and equal ones by hotkey.
    pub rank: u32,
}

fn rank(mut rows: Vec<ValidatorRow>) -> Vec<ValidatorDto> {
    rows.sort_by(|a, b| {
        b.global_weighted_stake
            .cmp(&a.global_weighted_stake)
            .then_with(|| a.hotkey.cmp(&b.hotkey))
    });

    (1..)
        .zip(rows)
        .map(|(rank, row)| ValidatorDto {
            hotkey: row.hotkey,
            name: row.name,
            global_weighted_stake: AmountString(row.global_weighted_stake),
            global_nominators: row.global_nominators,
            active_subnets: row.active_subnets,
            rank,
        })
        .collect()
}

/// Every validator with stake, ranked by its `global_weighted_stake`.
#[utoipa::path(
    get,
    path = "/v1/validators",
    tag = "v1",
    operation_id = "validators",
    responses(
        (status = 200, description = "One row per validator with stake, by rank", body = List<ValidatorDto>,
            headers(
                ("ETag" = String, description = "A weak validator of the answer. Send it back in \
                    `If-None-Match`"),
                ("Cache-Control" = String, description = "`public, max-age=N`. N is the seconds \
                    until the rows are due to change, and at least 12"),
            )),
        (status = 304, description = "The answer that `If-None-Match` names is still the newest. \
            No body. Carries the `ETag` and `Cache-Control` of the 200"),
        (status = 503, description = "The database is unavailable, or the server is overloaded. \
            Carries `Retry-After: 1`", body = Problem, content_type = "application/problem+json"),
        (status = 504, description = "The request ran past 10 seconds", body = Problem,
            content_type = "application/problem+json"),
    ),
)]
pub(super) async fn list(State(s): State<AppState>, asked: Asked) -> Result<Response, ApiError> {
    answer(&s, Resource::Validators, &asked, |reading| async {
        let rows = rank(s.db.staked_validators().await?);

        Ok(List::whole(rows, reading.as_of))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(hotkey: u8, global_weighted_stake: u128) -> ValidatorRow {
        ValidatorRow {
            hotkey: Hotkey::new([hotkey; 32]),
            owner: None,
            name: None,
            take: 0,
            global_weighted_stake,
            global_nominators: 0,
            active_subnets: 0,
        }
    }

    #[test]
    fn rank_orders_by_stake_then_by_hotkey_whatever_the_input_order() {
        let ranked = rank(vec![row(9, 5), row(4, 1), row(2, 5), row(7, 8), row(3, 5)]);

        let ranks: Vec<(u8, u128, u32)> = ranked
            .iter()
            .map(|dto| (dto.hotkey.bytes()[0], dto.global_weighted_stake.0, dto.rank))
            .collect();
        assert_eq!(
            ranks,
            [(7, 8, 1), (2, 5, 2), (3, 5, 3), (9, 5, 4), (4, 1, 5)]
        );
    }
}
