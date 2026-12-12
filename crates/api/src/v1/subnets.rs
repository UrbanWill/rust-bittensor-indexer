//! `GET /v1/subnets`: every subnet with a pool at the newest block in `subnet_price`, with its
//! change over the day before and the identity its owner set.

use crate::amount::AmountString;
use crate::envelope::List;
use crate::error::Problem;
use crate::resource::Resource;
use crate::respond::{Asked, answer};
use crate::{ApiError, AppState};
use axum::extract::State;
use axum::response::Response;
use bt_domain::{BlockNumber, NetUid, SubnetIdentity, alpha_value, price_change_1d, volume_1d};
use bt_store::{PoolRow, SubnetRow};
use serde::Serialize;
use utoipa::ToSchema;

/// One subnet: its pool, and its identity. Every amount is a string of decimal digits whose
/// field name ends in its unit. Every key is always present.
#[derive(Debug, Serialize, ToSchema)]
pub struct SubnetDto {
    /// The subnet.
    #[schema(value_type = u16)]
    pub netuid: NetUid,
    /// The price of one whole alpha, in rao. `"23400000"` is 0.0234 TAO per alpha.
    pub price_rao: AmountString,
    /// The change of the price since the day-ago row, as the ratio `(price − old) / old`, so a
    /// rise of 5% is 0.05. `null` with no day-ago row, and when the day-ago price is 0. 0 means
    /// the price is the same.
    #[schema(required = true)]
    pub price_change_1d: Option<f64>,
    /// The TAO in the pool, in rao.
    pub tao_reserve_rao: AmountString,
    /// The alpha in the pool, in raw alpha, of which 10^9 make one alpha.
    pub alpha_reserve_alpha_raw: AmountString,
    /// The alpha outside the pool, which stakers hold, in raw alpha.
    pub alpha_out_alpha_raw: AmountString,
    /// The value in rao of all the subnet's alpha at `price_rao`, floored:
    /// `price_rao × (alpha_reserve_alpha_raw + alpha_out_alpha_raw) / 10^9`.
    pub market_cap_rao: AmountString,
    /// The rao traded since the day-ago row. `null` with no day-ago row, and when the chain's
    /// lifetime counter went down. `"0"` means nothing traded.
    #[schema(required = true)]
    pub volume_1d_rao: Option<AmountString>,
    /// The block of the day-ago row, which is the subnet's newest row from 26 to 24 hours before
    /// the newest block. `null` when the subnet has no row there.
    #[schema(value_type = Option<u32>, required = true)]
    pub day_ago_block: Option<BlockNumber>,
    /// The identity the subnet's owner set. `null` when the owner set none.
    #[schema(required = true)]
    pub identity: Option<SubnetIdentityDto>,
}

/// The identity a subnet's owner set. Every key is always present. A field the owner left empty
/// is `null`.
#[derive(Debug, Serialize, ToSchema)]
pub struct SubnetIdentityDto {
    /// The subnet's name.
    #[schema(required = true)]
    pub name: Option<String>,
    /// What the subnet does.
    #[schema(required = true)]
    pub description: Option<String>,
    /// The subnet's website.
    #[schema(required = true)]
    pub url: Option<String>,
    /// The repository link.
    #[schema(required = true)]
    pub github_repo: Option<String>,
    /// The Discord link.
    #[schema(required = true)]
    pub discord: Option<String>,
    /// The owner's contact.
    #[schema(required = true)]
    pub contact: Option<String>,
    /// The logo image link.
    #[schema(required = true)]
    pub logo_url: Option<String>,
    /// Anything else the owner added.
    #[schema(required = true)]
    pub additional: Option<String>,
    /// The block at which the identity last changed.
    #[schema(value_type = u32)]
    pub updated_at_block: BlockNumber,
}

impl SubnetIdentityDto {
    fn new(updated_at_block: BlockNumber, identity: &SubnetIdentity) -> SubnetIdentityDto {
        let identity = identity.clone();

        SubnetIdentityDto {
            name: identity.name,
            description: identity.description,
            url: identity.url,
            github_repo: identity.github_repo,
            discord: identity.discord,
            contact: identity.contact,
            logo_url: identity.logo_url,
            additional: identity.additional,
            updated_at_block,
        }
    }
}

/// The body row of a subnet: `row.pool` is its row at the tip block, and `row.day_ago` its newest
/// row 24 to 26 hours before the tip.
fn subnet_dto(row: &SubnetRow) -> SubnetDto {
    let (cur, day_ago): (&PoolRow, Option<&PoolRow>) = (&row.pool, row.day_ago.as_ref());
    let total_alpha = cur.alpha_reserve.strict_add(cur.alpha_out);
    let day_ago_volume = day_ago.map(|row| row.lifetime_volume);
    let volume = volume_1d(cur.lifetime_volume, day_ago_volume).unwrap_or_else(|went_down| {
        tracing::warn!(
            netuid = cur.netuid.get(),
            lifetime_volume = %went_down.cur,
            day_ago_lifetime_volume = %went_down.old,
            "a subnet's lifetime volume went down, so its volume over the day is null"
        );
        None
    });

    SubnetDto {
        netuid: cur.netuid,
        price_rao: cur.price.into(),
        price_change_1d: price_change_1d(cur.price, day_ago.map(|row| row.price)),
        tao_reserve_rao: cur.tao_reserve.into(),
        alpha_reserve_alpha_raw: cur.alpha_reserve.into(),
        alpha_out_alpha_raw: cur.alpha_out.into(),
        market_cap_rao: AmountString(alpha_value(cur.price, total_alpha)),
        volume_1d_rao: volume.map(AmountString),
        day_ago_block: day_ago.map(|row| row.block),
        identity: row
            .identity
            .as_ref()
            .map(|(updated, identity)| SubnetIdentityDto::new(*updated, identity)),
    }
}

/// Every subnet with a pool at the newest block, with its change over the day before and its
/// identity.
#[utoipa::path(
    get,
    path = "/v1/subnets",
    tag = "v1",
    operation_id = "subnets",
    responses(
        (status = 200, description = "One row per subnet, by netuid. Empty before the first \
            block", body = List<SubnetDto>,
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
    answer(&s, Resource::Subnets, &asked, |reading| async {
        let subnets = s.db.subnets_at_tip().await?;
        let rows = subnets.map_or_else(Vec::new, |subnets| subnet_dtos(&subnets.rows));

        Ok(List::whole(rows, reading.as_of))
    })
    .await
}

/// The body of `GET /v1/subnets` for `rows`. Public for the benchmark that times it.
#[doc(hidden)]
pub fn subnet_dtos(rows: &[SubnetRow]) -> Vec<SubnetDto> {
    rows.iter().map(subnet_dto).collect()
}
