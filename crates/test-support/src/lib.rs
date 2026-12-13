//! What the tests and benchmarks of several crates share: a test database server, a migrated
//! database for each test, jobs over synthetic blocks, and requests through the API's router.
//! Only `[dev-dependencies]` name this crate.

#![allow(clippy::unwrap_used, clippy::expect_used)]

pub mod api;
pub mod apy;
pub mod db;
pub mod ingest;
