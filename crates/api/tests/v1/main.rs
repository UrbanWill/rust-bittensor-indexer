#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The data routes through the router, on seeded rows, with the exact bodies they answer.

mod admission;
mod as_of;
mod conditional;
mod document;
mod stake;
mod subnets;
#[path = "../support/mod.rs"]
mod support;
mod validators;

use bt_api::{ApiConfig, router};
use bt_store::Store;
use support::{Answer, db};

async fn get(store: Store, path: &str) -> Answer {
    let app = router(support::state(store, ApiConfig::default()));

    support::get(app, path).await
}
