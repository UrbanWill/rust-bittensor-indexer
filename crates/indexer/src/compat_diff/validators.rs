//! `/validators`, read from the `validators` snapshot.

use super::client::Body;
use super::snapshot::SnapshotRoute;
use super::{Route, Rows};
use bt_domain::VALIDATORS;

/// `GET /validators`, rows by hotkey, ordered by stake with ties in any order.
pub const ROUTE: SnapshotRoute = SnapshotRoute {
    route: Route::Validators.name(),
    path: "validators",
    body: Body::Array,
    job: VALIDATORS,
    rows: Rows {
        key: &["hotkey"],
        keep: &[
            "hotkey",
            "name",
            "global_weighted_stake",
            "global_nominators",
            "active_subnets",
            "rank",
        ],
        apy: &[],
        sort: "global_weighted_stake",
    },
};
