//! `/v1/subnet-identities`, read from the `identities` snapshot.

use super::client::Body;
use super::snapshot::SnapshotRoute;
use super::{Route, Rows};
use bt_domain::IDENTITIES;

/// `GET /v1/subnet-identities`, the rows of its `subnets` array by netuid.
pub const ROUTE: SnapshotRoute = SnapshotRoute {
    route: Route::SubnetIdentities.name(),
    path: "v1/subnet-identities",
    body: Body::Field("subnets"),
    job: IDENTITIES,
    rows: Rows {
        key: &["netuid"],
        keep: &[
            "netuid",
            "name",
            "description",
            "url",
            "githubRepo",
            "discord",
            "contact",
            "logoUrl",
            "additional",
        ],
        apy: &[],
        sort: "netuid",
    },
};
