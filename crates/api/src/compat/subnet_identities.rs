//! `GET /v1/subnet-identities`: the owner-set identity of every subnet, from `subnet_identity`.

use crate::error::Problem;
use crate::resource::Resource;
use crate::respond::{Asked, answer};
use crate::{ApiError, AppState};
use axum::extract::State;
use axum::response::Response;
use bt_domain::{BlockNumber, NetUid, SubnetIdentity};
use serde::Serialize;
use utoipa::ToSchema;

/// The body of `GET /v1/subnet-identities`, an object and not a bare array.
#[derive(Debug, Serialize, ToSchema)]
pub struct SubnetIdentitiesBody {
    /// One entry per subnet with an identity, ordered by netuid.
    pub subnets: Vec<SubnetIdentityDto>,
}

/// One subnet's identity. Every key is always present, because tao-data-api's schema fails on a
/// missing key. A field the owner left empty is `null`.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubnetIdentityDto {
    /// The subnet.
    #[schema(value_type = u16)]
    pub netuid: NetUid,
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
    /// The block at which the identity last changed. tao-data-api drops it.
    #[schema(value_type = u32)]
    pub updated_at_block: BlockNumber,
}

/// The owner-set identity of every subnet that has one.
#[utoipa::path(
    get,
    path = "/v1/subnet-identities",
    tag = "compat",
    operation_id = "subnet_identities",
    responses(
        (status = 200, description = "One identity per subnet that has one", body = SubnetIdentitiesBody,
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
    answer(&s, Resource::SubnetIdentities, &asked, |_| async {
        let rows = s.db.subnet_identities().await?;

        Ok(SubnetIdentitiesBody {
            subnets: rows
                .into_iter()
                .map(|(updated, identity)| SubnetIdentityDto::new(updated, identity))
                .collect(),
        })
    })
    .await
}

impl SubnetIdentityDto {
    fn new(updated_at_block: BlockNumber, identity: SubnetIdentity) -> SubnetIdentityDto {
        SubnetIdentityDto {
            netuid: identity.netuid,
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
