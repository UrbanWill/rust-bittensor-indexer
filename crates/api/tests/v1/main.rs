#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The data routes through the router, on seeded rows, with the exact bodies they answer.

mod admission;
mod as_of;
mod conditional;
mod document;
mod stake;
mod subnets;
use bt_test_support::api as support;
mod validators;

use axum::Router;
use bt_api::{ApiConfig, router};
use bt_store::Store;
use support::{Answer, db};

fn app(store: &Store) -> Router {
    router(support::state(store.clone(), ApiConfig::default()))
}

async fn get(store: Store, path: &str) -> Answer {
    support::get(app(&store), path).await
}
