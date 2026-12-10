//! `/validators`, read from the `validators` snapshot.

use super::Rows;
use super::client::Body;
use super::snapshot::SnapshotRoute;
use bt_domain::VALIDATORS;

/// `GET /validators`, rows by hotkey, ordered by stake with ties in any order.
pub const ROUTE: SnapshotRoute = SnapshotRoute {
    route: "validators",
    path: "validators",
    body: Body::Array,
    job: VALIDATORS,
    rows: Rows {
        key: &["hotkey"],
        // The keys of the `validator` schema in `tests/compat/tda-schemas.mjs`.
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
