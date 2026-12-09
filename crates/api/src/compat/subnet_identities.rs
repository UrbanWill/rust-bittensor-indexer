//! `GET /v1/subnet-identities`: the owner-set identity of every subnet, from `subnet_identity`.

use crate::{ApiError, AppState};
use axum::Json;
use axum::extract::State;
use bt_domain::{BlockNumber, NetUid, SubnetIdentity};
use serde::Serialize;

/// The body of `GET /v1/subnet-identities`, an object and not a bare array.
#[derive(Debug, Serialize)]
pub struct SubnetIdentitiesBody {
    /// One entry per subnet with an identity, ordered by netuid.
    pub subnets: Vec<SubnetIdentityDto>,
}

/// One subnet's identity. Every key is always present, because tao-data-api's schema fails on a
/// missing key. A field the owner left empty is `null`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubnetIdentityDto {
    /// The subnet.
    pub netuid: NetUid,
    /// The subnet's name.
    pub name: Option<String>,
    /// What the subnet does.
    pub description: Option<String>,
    /// The subnet's website.
    pub url: Option<String>,
    /// The repository link, `githubRepo`.
    pub github_repo: Option<String>,
    /// The Discord link.
    pub discord: Option<String>,
    /// The owner's contact.
    pub contact: Option<String>,
    /// The logo image link, `logoUrl`.
    pub logo_url: Option<String>,
    /// Anything else the owner added.
    pub additional: Option<String>,
    /// The block at which the identity last changed. tao-data-api drops it.
    pub updated_at_block: BlockNumber,
}

pub(super) async fn list(
    State(s): State<AppState>,
) -> Result<Json<SubnetIdentitiesBody>, ApiError> {
    let rows = s.db.subnet_identities().await?;

    Ok(Json(SubnetIdentitiesBody {
        subnets: rows
            .into_iter()
            .map(|(updated, identity)| SubnetIdentityDto::new(updated, identity))
            .collect(),
    }))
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
