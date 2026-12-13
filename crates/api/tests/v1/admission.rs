//! How many requests the data routes let in, against the connections of their pool.

use crate::db;
use crate::stake::{FULL_TAKE, ROOT_FALLING_PRICE, seeded_at, stakes_of};
use crate::support::{self, Answer};
use axum::Router;
use axum::http::StatusCode;
use bt_api::{ApiConfig, CONNECTIONS_PER_REQUEST, router};
use bt_store::{PoolSettings, Store};
use sqlx::PgTransaction;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

/// A server over the pool `pool` on the database at `url`, which lets in as many requests as
/// `api.max_concurrent_requests` may be for that pool. Every connection of the pool is open, so
/// a request waits only for a busy one.
async fn serving(url: &str, pool: PoolSettings) -> Router {
    let config = ApiConfig {
        db_max_connections: pool.max_connections,
        max_concurrent_requests: usize::try_from(pool.max_connections / CONNECTIONS_PER_REQUEST)
            .unwrap(),
        ..ApiConfig::default()
    };
    config.validate().unwrap();
    let store = Store::connect_lazy(url, pool).unwrap();
    support::open_connections(&store, usize::try_from(pool.max_connections).unwrap()).await;

    router(support::state(store, config))
}

const OVERLOADED: &str = r#"{"detail":"server overloaded","status":503,"title":"Service Unavailable","type":"/problems/overloaded"}"#;

/// Takes a lock that every read of `validator_subnet` waits for, until the transaction ends.
async fn lock_the_stakes(admin: &Store) -> PgTransaction<'static> {
    let mut lock = admin.begin().await.unwrap();
    sqlx::query("LOCK TABLE validator_subnet IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();

    lock
}

/// Sends one request to each of `paths`, and returns once the statement of each waits for the
/// lock, so that each holds a connection.
async fn waiting_requests(
    app: &Router,
    admin: &Store,
    paths: &[&'static str],
) -> Vec<JoinHandle<Answer>> {
    let requests = paths
        .iter()
        .map(|path| tokio::spawn(support::get(app.clone(), path)))
        .collect();
    let all = i64::try_from(paths.len()).unwrap();
    until("each statement waits for the lock", async || {
        waiting_for_a_lock(admin).await >= all
    })
    .await;

    requests
}

/// Returns once `holds` answers true, asking every 10 ms. A state that never comes fails the
/// test after 30 s, where a bare loop would hang it.
pub(crate) async fn until(what: &str, holds: impl AsyncFn() -> bool) {
    let waiting = async {
        while !holds().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };

    let waited = tokio::time::timeout(Duration::from_secs(30), waiting).await;
    assert!(waited.is_ok(), "after 30 s it does not hold that {what}");
}

/// The sessions of this database that wait for a lock.
pub(crate) async fn waiting_for_a_lock(admin: &Store) -> i64 {
    let mut tx = admin.begin().await.unwrap();

    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity \
         WHERE datname = current_database() AND wait_event_type = 'Lock'",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap()
}

#[tokio::test]
async fn every_data_route_answers_through_a_pool_of_one_connection() {
    let (_admin, url) = seeded_at().await;
    let one_connection = PoolSettings {
        acquire_timeout: Duration::from_millis(500),
        ..PoolSettings::api(1)
    };
    let app = serving(&url, one_connection).await;

    for path in [
        "/v1/subnets".to_owned(),
        "/v1/validators".to_owned(),
        "/v1/subnets/7/stakes".to_owned(),
        "/v1/subnets/0/stakes".to_owned(),
        stakes_of(ROOT_FALLING_PRICE),
        stakes_of(FULL_TAKE).replace("/stakes", ""),
    ] {
        let answer = support::get(app.clone(), &path).await;

        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
    }
}

/// The migrations grant a role that only connects every table the routes read.
#[tokio::test]
async fn every_route_answers_through_a_role_that_only_reads() {
    let (_admin, url) = seeded_at().await;
    db::login_role("bt_test_reader").await;
    let app = serving(&db::as_role(&url, "bt_test_reader"), PoolSettings::api(1)).await;

    for path in [
        "/v1/subnets".to_owned(),
        "/v1/validators".to_owned(),
        "/v1/subnets/7/stakes".to_owned(),
        "/v1/subnets/0/stakes".to_owned(),
        stakes_of(ROOT_FALLING_PRICE),
        stakes_of(FULL_TAKE).replace("/stakes", ""),
        "/status".to_owned(),
    ] {
        let answer = support::get(app.clone(), &path).await;

        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
    }
}

#[tokio::test]
async fn a_request_beyond_the_pool_is_shed_at_once_while_the_pool_is_busy() {
    let (admin, url) = db::migrated().await;
    support::pools(&admin, &[1, 2, 3]).await;
    let acquire_timeout = PoolSettings::api(2).acquire_timeout;
    let app = serving(&url, PoolSettings::api(2)).await;
    let lock = lock_the_stakes(&admin).await;
    let busy = ["/v1/subnets/1/stakes", "/v1/subnets/2/stakes"];
    let busy = waiting_requests(&app, &admin, &busy).await;

    let asked = Instant::now();
    let extra = support::get(app.clone(), "/v1/subnets/3/stakes").await;
    let answered_after = asked.elapsed();

    assert_eq!(extra.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(extra.body, OVERLOADED);
    assert_eq!(extra.header("retry-after"), Some("1"));
    assert_eq!(extra.header("cache-control"), None);
    assert!(
        answered_after < acquire_timeout / 2,
        "the request waited {answered_after:?}, and the pool gives up after {acquire_timeout:?}"
    );

    lock.commit().await.unwrap();
    for request in busy {
        let answer = request.await.unwrap();
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert!(support::data(&answer.body).is_empty(), "{}", answer.body);
    }
}

/// A request whose client hangs up frees its place at once, and its connection only when its
/// statement ends. The next request is let in and finds the pool full.
#[tokio::test]
async fn a_pool_kept_full_by_requests_whose_clients_hung_up_answers_overloaded() {
    let (admin, url) = db::migrated().await;
    let acquire_timeout = Duration::from_millis(300);
    let pool = PoolSettings {
        acquire_timeout,
        ..PoolSettings::api(2)
    };
    let app = serving(&url, pool).await;
    let lock = lock_the_stakes(&admin).await;
    let hung_up = ["/v1/subnets/1/stakes", "/v1/subnets/2/stakes"];
    for request in waiting_requests(&app, &admin, &hung_up).await {
        request.abort();
        assert!(request.await.is_err_and(|ended| ended.is_cancelled()));
    }

    let asked = Instant::now();
    let answer = support::get(app.clone(), "/v1/subnets").await;
    let answered_after = asked.elapsed();

    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.body, OVERLOADED);
    assert_eq!(answer.header("retry-after"), Some("1"));
    assert_eq!(answer.header("cache-control"), None);
    assert!(
        answered_after >= acquire_timeout,
        "the request was let in, so it waited for a connection, and it took {answered_after:?}"
    );

    lock.commit().await.unwrap();
    let after = support::get(app, "/v1/subnets").await;
    assert_eq!(after.status, StatusCode::OK, "{}", after.body);
}
