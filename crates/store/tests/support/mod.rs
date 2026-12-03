#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]
//! One TimescaleDB container per test binary, and a database of its own for each test.

use bt_store::{PoolSettings, Store};
use sqlx::{Connection, Executor, PgConnection};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tokio::sync::{Mutex, OnceCell};

/// The image of `deploy/compose.yaml`, without its digest.
pub const IMAGE: &str = "timescale/timescaledb";
pub const TAG: &str = "2.31.0-pg17";

const TEMPLATE: &str = "bt_template";

struct Server {
    port: u16,
    /// Held so the container is never dropped, and so never removed when the test binary exits.
    _container: ContainerAsync<Postgres>,
}

static SERVER: OnceCell<Server> = OnceCell::const_new();
static NEXT_DATABASE: AtomicU32 = AtomicU32::new(0);
/// Two clones of one template at once fail with SQLSTATE 55006.
static CLONE: Mutex<()> = Mutex::const_new(());

/// A migrated database for this test, and its URL.
pub async fn migrated() -> (Store, String) {
    let url = clone_of(TEMPLATE).await;
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();

    (store, url)
}

/// The URL of a database with no tables and no extensions, for this test.
pub async fn empty() -> String {
    clone_of("template0").await
}

async fn clone_of(template: &str) -> String {
    let server = SERVER.get_or_init(start).await;
    let database = format!("test_{}", NEXT_DATABASE.fetch_add(1, Ordering::Relaxed));
    let _guard = CLONE.lock().await;
    let mut admin = PgConnection::connect(&url(server.port, "postgres"))
        .await
        .unwrap();
    admin
        .execute(format!("CREATE DATABASE {database} TEMPLATE {template}").as_str())
        .await
        .unwrap();
    admin.close().await.unwrap();

    url(server.port, &database)
}

async fn start() -> Server {
    let name = format!("bt-test-{}", env!("CARGO_CRATE_NAME"));
    Command::new("docker")
        .args(["rm", "--force", &name])
        .output()
        .unwrap();
    // The scheduler keeps a session open in the template, and cloning then fails with 55006.
    let container = Postgres::default()
        .with_name(IMAGE)
        .with_tag(TAG)
        .with_container_name(name)
        .with_cmd(["-c", "timescaledb.max_background_workers=0"])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();

    let mut admin = PgConnection::connect(&url(port, "postgres")).await.unwrap();
    admin
        .execute(format!("CREATE DATABASE {TEMPLATE} TEMPLATE template0").as_str())
        .await
        .unwrap();
    admin.close().await.unwrap();
    Store::migrate(&url(port, TEMPLATE)).await.unwrap();

    Server {
        port,
        _container: container,
    }
}

fn url(port: u16, database: &str) -> String {
    format!("postgres://postgres:postgres@127.0.0.1:{port}/{database}")
}
