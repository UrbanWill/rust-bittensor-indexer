//! `GET /v1/validators` and `GET /v1/validators/{hotkey}`: the validators, by the rank their
//! snapshot gave them.

use crate::amount::AmountString;
use crate::envelope::{Item, List};
use crate::error::Problem;
use crate::extract::{ApiQuery, HotkeyPath, NoQuery};
use crate::page::{self, Cursor};
use crate::resource::Resource;
use crate::respond::{Asked, answer};
use crate::{ApiError, AppState};
use axum::extract::State;
use axum::response::Response;
use bt_domain::Hotkey;
use bt_store::{Page, RankedValidator};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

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
    /// The hotkey's stake over every subnet as one figure in rao: each subnet's stake at the
    /// subnet's moving price, and the root stake times the chain's TAO weight. It is not the
    /// sum of the `stake_value_rao` of its stakes, which use the pool price.
    pub weighted_stake_rao: AmountString,
    /// The number of coldkeys that stake to the hotkey.
    pub nominators: u32,
    /// The number of subnets where the hotkey earned dividends in the last epoch.
    pub active_subnets: u32,
    /// The position from 1 by `weighted_stake_rao`, largest first, and equal ones by hotkey, as
    /// the snapshot stored it. `null` for a `weighted_stake_rao` of 0, which only
    /// `GET /v1/validators/{hotkey}` serves.
    #[schema(required = true)]
    pub rank: Option<u32>,
}

impl From<RankedValidator> for ValidatorDto {
    fn from(validator: RankedValidator) -> ValidatorDto {
        let row = validator.row;

        ValidatorDto {
            hotkey: row.hotkey,
            name: row.name,
            weighted_stake_rao: AmountString(row.global_weighted_stake),
            nominators: row.global_nominators,
            active_subnets: row.active_subnets,
            rank: validator.rank,
        }
    }
}

/// The query of `GET /v1/validators`, as the client sent it.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ValidatorsQuery {
    /// The most rows to return, from 1 to 1000. Any other value answers 400.
    #[param(value_type = Option<u32>, default = 100, minimum = 1, maximum = 1000)]
    limit: Option<String>,
    /// The `next_cursor` of the page before. The answer starts after the last row of that
    /// page. Without it the answer starts at the first row.
    cursor: Option<String>,
    /// Only validators whose `weighted_stake_rao` is this many rao or more. A string of decimal
    /// digits.
    #[param(pattern = "^[0-9]+$")]
    min_stake_rao: Option<String>,
}

/// The validators with stake, by rank.
#[utoipa::path(
    get,
    path = "/v1/validators",
    tag = "v1",
    operation_id = "validators",
    params(ValidatorsQuery),
    responses(
        (status = 200, description = "One row per validator with stake, by rank, `limit` rows at \
            most", body = List<ValidatorDto>,
            headers(
                ("ETag" = String, description = "A weak validator of the answer. Send it back in \
                    `If-None-Match`"),
                ("Cache-Control" = String, description = "`public, max-age=N`. N is the seconds \
                    until the rows are due to change, and at least 12"),
            )),
        (status = 304, description = "The answer that `If-None-Match` names is still the newest. \
            No body. Carries the `ETag` and `Cache-Control` of the 200"),
        (status = 400, description = "`limit` is not from 1 to 1000, `cursor` is not a \
            `next_cursor` of this route, `min_stake_rao` is not a whole number of rao, or the query \
            holds another parameter or one twice",
            body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "The database is unavailable, or the server is overloaded. \
            Carries `Retry-After: 1`", body = Problem, content_type = "application/problem+json"),
        (status = 504, description = "The request ran past 10 seconds", body = Problem,
            content_type = "application/problem+json"),
    ),
)]
pub(super) async fn list(
    ApiQuery(query): ApiQuery<ValidatorsQuery>,
    State(s): State<AppState>,
    asked: Asked,
) -> Result<Response, ApiError> {
    let limit = page::limit(query.limit.as_deref())?;
    let after = page::after(query.cursor.as_deref(), |cursor| match cursor {
        Cursor::Validator(rank) => Some(rank),
        _ => None,
    })?;
    let min_stake = match query.min_stake_rao.as_deref() {
        Some(digits) => digits.parse::<u128>().map_err(|_| {
            ApiError::invalid(
                "min_stake_rao",
                "min_stake_rao must be a whole number of rao",
            )
        })?,
        None => 0,
    };
    let page = Page { after, limit };
    let resource = Resource::Validators { page, min_stake };

    answer(&s, resource, &asked, |reading| async {
        let one_more = Page {
            after,
            limit: limit.saturating_add(1),
        };
        let rows = s.db.staked_validators(one_more, min_stake).await?;
        // Every row of the list has a rank. The cursor of one that had none would start over.
        let (rows, next_cursor) =
            page::split(rows, limit, |row| Cursor::Validator(row.rank.unwrap_or(0)));
        let rows = rows.into_iter().map(ValidatorDto::from).collect();

        Ok(List::page(rows, next_cursor, reading.as_of))
    })
    .await
}

/// One validator of the newest snapshot, also with a stake of 0.
#[utoipa::path(
    get,
    path = "/v1/validators/{hotkey}",
    tag = "v1",
    operation_id = "validator",
    params(("hotkey" = String, Path, description = "The hotkey, as an SS58 address with prefix 42")),
    responses(
        (status = 200, description = "The validator, as a row of `GET /v1/validators`",
            body = Item<ValidatorDto>,
            headers(
                ("ETag" = String, description = "A weak validator of the answer. Send it back in \
                    `If-None-Match`"),
                ("Cache-Control" = String, description = "`public, max-age=N`. N is the seconds \
                    until the rows are due to change, and at least 12"),
            )),
        (status = 304, description = "The answer that `If-None-Match` names is still the newest. \
            No body. Carries the `ETag` and `Cache-Control` of the 200"),
        (status = 400, description = "The hotkey is not an SS58 address with prefix 42, or the \
            query holds a parameter", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "The newest snapshot has no validator with this hotkey",
            body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "The database is unavailable, or the server is overloaded. \
            Carries `Retry-After: 1`", body = Problem, content_type = "application/problem+json"),
        (status = 504, description = "The request ran past 10 seconds", body = Problem,
            content_type = "application/problem+json"),
    ),
)]
pub(super) async fn one(
    HotkeyPath(hotkey): HotkeyPath,
    _: ApiQuery<NoQuery>,
    State(s): State<AppState>,
    asked: Asked,
) -> Result<Response, ApiError> {
    answer(&s, Resource::Validator(hotkey), &asked, |reading| async {
        let validator = s.db.validator(hotkey).await?.ok_or(ApiError::NotFound {
            resource: "validator",
        })?;

        Ok(Item {
            data: ValidatorDto::from(validator),
            as_of: reading.as_of,
        })
    })
    .await
}
