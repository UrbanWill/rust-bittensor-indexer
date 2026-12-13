//! A TimescaleDB server for the tests, and a database of its own for each test.
//!
//! With `BT_TEST_DATABASE_URL` set, every test binary uses that server, which
//! `scripts/test-db.sh` starts. Without it, each test binary starts a container of its own.
//! Each process clones its tests' databases from a template of its own, and names both after a
//! run id, so two runs that share a server never touch each other's databases.

use bt_store::{PoolSettings, Store};
use sqlx::{Connection, Executor, PgConnection, Row};
use std::collections::BTreeMap;
use std::hash::{BuildHasher, RandomState};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tokio::sync::{Mutex, OnceCell};

/// The image of the test database server: the one the `db` service of `deploy/compose.yaml`
/// pins, as `name:tag@digest`.
pub fn image() -> &'static str {
    include_str!("../../../deploy/compose.yaml")
        .lines()
        .find_map(|line| {
            let image = line.trim().strip_prefix("image: ")?;
            image.starts_with("timescale/timescaledb:").then_some(image)
        })
        .unwrap()
}

const SHARED_URL: &str = "BT_TEST_DATABASE_URL";
/// The container of the server at `SHARED_URL`, as `scripts/test-db.sh` names it.
const SHARED_NAME: &str = "BT_TEST_DB_NAME";

struct Server {
    /// The URL without a database, such as `postgres://u:p@127.0.0.1:5432`.
    base: String,
    template: String,
    run: i64,
    /// Holds the advisory lock on `run` for the life of the process. When the process ends the
    /// session ends, and a later run may drop this run's databases.
    _liveness: Mutex<PgConnection>,
    /// The name of the Docker container the server runs in.
    container: String,
    _container: Option<ContainerAsync<Postgres>>,
}

static SERVER: OnceCell<Server> = OnceCell::const_new();
static NEXT_DATABASE: AtomicU32 = AtomicU32::new(0);
/// Two clones of one template at once fail with SQLSTATE 55006.
static CLONE: Mutex<()> = Mutex::const_new(());

/// A database of its own with every migration applied, and its URL.
pub async fn migrated() -> (Store, String) {
    let server = server().await;
    let url = clone_of(server, &server.template).await;
    let settings = PoolSettings {
        application_name: "test",
        ..PoolSettings::ingest()
    };
    let store = Store::connect(&url, settings).await.unwrap();

    (store, url)
}

/// The URL of a database of its own with no migration applied.
pub async fn empty() -> String {
    clone_of(server().await, "template0").await
}

/// Runs `sql` in a transaction of its own on `store`, and commits it.
pub async fn execute(store: &Store, sql: &str) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(sql).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

/// Runs `sql` on a connection of its own to `url`.
pub async fn execute_at(url: &str, sql: &str) -> Result<(), sqlx::Error> {
    let mut conn = PgConnection::connect(url).await?;
    sqlx::query(sql).execute(&mut conn).await?;

    Ok(())
}

/// The password of every role that `login_role` creates.
const ROLE_PASSWORD: &str = "test";

/// Creates `role` on the test server, with `LOGIN` and no other attribute, unless it exists.
/// Roles belong to the server, so the test binaries that share one create it once between them.
pub async fn login_role(role: &str) {
    let server = server().await;
    let mut admin = PgConnection::connect(&url(&server.base, "postgres"))
        .await
        .unwrap();
    let create = format!(
        "DO $$ BEGIN CREATE ROLE {role} LOGIN PASSWORD '{ROLE_PASSWORD}'; \
         EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$"
    );
    admin.execute(create.as_str()).await.unwrap();
    admin.close().await.unwrap();
}

/// `url` with the user and password of a role that `login_role` created.
pub fn as_role(url: &str, role: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap();
    let (_, host) = rest.rsplit_once('@').unwrap();

    format!("{scheme}://{role}:{ROLE_PASSWORD}@{host}")
}

/// An empty database that `role` owns, with the TimescaleDB extension, which only a superuser
/// creates. `deploy/roles.sql` sets up the database of a deployment the same way.
pub async fn empty_owned_by(role: &str) -> String {
    login_role(role).await;
    let url = empty().await;
    let mut admin = PgConnection::connect(&url).await.unwrap();
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&mut admin)
        .await
        .unwrap();
    for statement in [
        format!("ALTER DATABASE {database} OWNER TO {role}"),
        "CREATE EXTENSION IF NOT EXISTS timescaledb".to_owned(),
    ] {
        admin.execute(statement.as_str()).await.unwrap();
    }
    admin.close().await.unwrap();

    url
}

/// Runs `deploy/roles.sql` with `psql` in the server's container, as a superuser, for the
/// database of `url` and the roles `writer` and `reader`, as an operator sets up a deployment.
/// A role that exists keeps its password. One that does not gets `ROLE_PASSWORD`.
pub async fn apply_roles(url: &str, writer: &str, reader: &str) {
    let applied = roles_sql(url, writer, reader, Some(ROLE_PASSWORD)).await;
    assert!(applied.is_ok(), "deploy/roles.sql failed: {applied:?}");
}

/// Runs `deploy/roles.sql` as `apply_roles` does, with `password` for both roles in the
/// environment of `psql`, or with no password, and returns what `psql` wrote to stderr when it
/// failed.
pub async fn roles_sql(
    url: &str,
    writer: &str,
    reader: &str,
    password: Option<&str>,
) -> Result<(), String> {
    let server = server().await;
    let database = url.rsplit('/').next().unwrap();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/roles.sql");
    let mut psql = Command::new("docker");
    psql.args(["exec", "--interactive"]);
    if let Some(password) = password {
        psql.env("DB_WRITER_PASSWORD", password)
            .env("DB_READER_PASSWORD", password)
            .args(["--env", "DB_WRITER_PASSWORD", "--env", "DB_READER_PASSWORD"]);
    }
    let ran = psql
        .arg(&server.container)
        .args([
            "psql",
            "--quiet",
            "--username",
            "postgres",
            "--dbname",
            "postgres",
        ])
        .args(["-v", &format!("writer={writer}")])
        .args(["-v", &format!("reader={reader}")])
        .args(["-v", &format!("database={database}"), "-f", "-"])
        .stdin(std::fs::File::open(script).unwrap())
        .output()
        .unwrap();
    if ran.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&ran.stderr).into_owned())
    }
}

async fn server() -> &'static Server {
    SERVER.get_or_init(start).await
}

async fn clone_of(server: &Server, template: &str) -> String {
    let n = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
    let database = format!("test_{}_{n}", server.run);
    let _guard = CLONE.lock().await;
    let mut admin = PgConnection::connect(&url(&server.base, "postgres"))
        .await
        .unwrap();
    admin
        .execute(format!("CREATE DATABASE {database} TEMPLATE {template}").as_str())
        .await
        .unwrap();
    admin.close().await.unwrap();

    url(&server.base, &database)
}

async fn start() -> Server {
    let (base, name, container) = match std::env::var(SHARED_URL) {
        Ok(shared) => {
            let name = std::env::var(SHARED_NAME).unwrap_or_else(|_| "bt-test-db".to_owned());
            (base_of(&shared), name, None)
        }
        Err(_) => {
            let (base, name, container) = start_container().await;
            (base, name, Some(container))
        }
    };
    let run = i64::try_from(RandomState::new().hash_one(std::process::id()) >> 1).unwrap();

    let mut liveness = PgConnection::connect(&url(&base, "postgres"))
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(run)
        .execute(&mut liveness)
        .await
        .unwrap();
    drop_dead_runs(&mut liveness, run).await;

    let template = format!("bt_template_{run}");
    liveness
        .execute(format!("CREATE DATABASE {template} TEMPLATE template0").as_str())
        .await
        .unwrap();
    Store::migrate(&url(&base, &template)).await.unwrap();

    Server {
        base,
        template,
        run,
        _liveness: Mutex::new(liveness),
        container: name,
        _container: container,
    }
}

/// Drops the databases of every earlier run whose process has ended, which shows as a free
/// advisory lock on its run id. A run takes its lock before it creates a database, so a run
/// that is still alive is never swept.
async fn drop_dead_runs(conn: &mut PgConnection, own: i64) {
    let names = sqlx::query(
        "SELECT datname FROM pg_database WHERE datname ~ '^(bt_template|test)_[0-9]+(_[0-9]+)?$'",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    let mut by_run: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for row in names {
        let name: String = row.get(0);
        let run = name
            .trim_start_matches("bt_template_")
            .trim_start_matches("test_")
            .split('_')
            .next()
            .and_then(|run| run.parse().ok());
        if let Some(run) = run.filter(|&run| run != own) {
            by_run.entry(run).or_default().push(name);
        }
    }

    for (run, databases) in by_run {
        let dead: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(run)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        if !dead {
            continue;
        }
        for database in databases {
            conn.execute(format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)").as_str())
                .await
                .unwrap();
        }
        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(run)
            .execute(&mut *conn)
            .await
            .unwrap();
    }
}

/// Starts this process's container. A static is never dropped, so testcontainers never removes
/// it. A detached shell waits for this process to end and removes the container then, even
/// after a panic or a kill.
async fn start_container() -> (String, String, ContainerAsync<Postgres>) {
    let name = format!(
        "bt-test-{}-{}-{:08x}",
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.file_stem()?.to_str().map(str::to_owned))
            .unwrap_or_default(),
        std::process::id(),
        RandomState::new().hash_one(0_u8) >> 32,
    );
    remove_when_this_process_ends(&name);
    let (name_of_image, tag) = image().split_once(':').unwrap();
    // The scheduler keeps a session open in the template, and cloning then fails with 55006.
    let container = Postgres::default()
        .with_name(name_of_image)
        .with_tag(tag)
        .with_container_name(&name)
        .with_label("bt-test", "1")
        .with_host_config_modifier(|config| config.auto_remove = Some(true))
        .with_cmd([
            "-c",
            "timescaledb.max_background_workers=0",
            "-c",
            "timescaledb.telemetry_level=off",
        ])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();

    (
        format!("postgres://postgres:postgres@127.0.0.1:{port}"),
        name,
        container,
    )
}

/// The shell ignores the signals of a Ctrl-C to the process group, so that it outlives the
/// test binary it watches.
#[expect(
    clippy::zombie_processes,
    reason = "the shell must outlive this process"
)]
fn remove_when_this_process_ends(container: &str) {
    Command::new("sh")
        .args([
            "-c",
            r#"trap '' INT TERM HUP
               while kill -0 "$1" 2>/dev/null; do sleep 1; done
               docker rm --force --volumes "$2" >/dev/null 2>&1"#,
            "bt-test-watcher",
        ])
        .arg(std::process::id().to_string())
        .arg(container)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
}

/// `postgres://u:p@host:port/db?x=y` without `/db?x=y`.
fn base_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let host = rest.split(['/', '?']).next().unwrap_or(rest);

    if scheme.is_empty() {
        host.to_owned()
    } else {
        format!("{scheme}://{host}")
    }
}

fn url(base: &str, database: &str) -> String {
    format!("{base}/{database}")
}
