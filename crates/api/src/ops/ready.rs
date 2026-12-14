use crate::AppState;
use crate::error::{Problem, ProblemType, problem};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bt_domain::{Checkpoint, Head, JobName, readiness};
use bt_store::{SchemaUse, Store, StoreError};
use std::time::Duration;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

const GAUGE_PERIOD: Duration = Duration::from_secs(10);

/// 200 when the database answers, holds exactly the migrations of this binary, and every job
/// that `ingest` runs follows the head. Otherwise 503, whose problem `detail` lists each
/// failure, separated by `; `.
///
/// How far back a job's history reaches does not count. `GET /status` reports it, and a value
/// that the history does not cover yet is `null` in its own response.
#[utoipa::path(
    get,
    path = "/readyz",
    tag = "ops",
    responses(
        (status = 200, description = "The database answers, its migrations are those of this \
            binary, and every job that `ingest` runs has committed a block and is at most 50 \
            blocks behind the head"),
        (status = 503, description = "The database does not answer, its migrations differ, or \
            a job lags or has committed nothing. `detail` lists each failure, separated by \
            `; `", body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn readyz(State(s): State<AppState>) -> Response {
    let failures = match check(&s).await {
        Ok(jobs) => jobs.not_ready(),
        Err(failure) => vec![failure],
    };
    if failures.is_empty() {
        StatusCode::OK.into_response()
    } else {
        problem(ProblemType::NotReady, &failures.join("; "), None)
    }
}

/// Sets `bt_history_seconds{worker}` and `bt_api_ready` every `GAUGE_PERIOD` until `token` is
/// cancelled.
pub async fn refresh_gauges(state: AppState, token: CancellationToken) {
    let mut every = tokio::time::interval(GAUGE_PERIOD);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let refresh = async {
            every.tick().await;
            check(&state).await
        };
        let checked = tokio::select! {
            () = token.cancelled() => return,
            checked = refresh => checked,
        };
        let jobs = checked.ok();
        for cp in jobs.iter().flat_map(|jobs| &jobs.checkpoints) {
            if let Some(history) = cp.history() {
                metrics::gauge!("bt_history_seconds", "worker" => cp.worker.clone()).set(history);
            }
        }
        let ready = jobs.is_some_and(|jobs| jobs.not_ready().is_empty());
        metrics::gauge!("bt_api_ready").set(u8::from(ready));
    }
}

pub(super) struct Jobs {
    pub(super) head: Option<Head>,
    pub(super) checkpoints: Vec<Checkpoint>,
    pub(super) disabled: Vec<JobName>,
}

impl Jobs {
    pub(super) async fn read(db: &Store) -> Result<Jobs, StoreError> {
        Ok(Jobs {
            head: db.chain_head().await?,
            checkpoints: db.checkpoints().await?,
            disabled: db.disabled_jobs().await?,
        })
    }

    pub(super) fn not_ready(&self) -> Vec<String> {
        let Some(head) = self.head else {
            return vec!["chain: no finalized head yet".to_owned()];
        };

        readiness(&self.checkpoints, &self.disabled, head.number)
            .err()
            .unwrap_or_default()
            .iter()
            .map(ToString::to_string)
            .collect()
    }
}

pub(super) async fn other_migrations(db: &Store) -> Result<Option<String>, StoreError> {
    match db.check_version(SchemaUse::Read).await {
        Ok(()) => Ok(None),
        Err(err @ StoreError::Version(_)) => {
            tracing::warn!(error = ?err, "the readiness check found other migrations");
            Ok(Some(
                "database: migrations do not match this binary".to_owned(),
            ))
        }
        Err(err) => Err(err),
    }
}

async fn check(s: &AppState) -> Result<Jobs, String> {
    let db = &s.ops_db;
    tokio::time::timeout(PROBE_TIMEOUT, db.ping())
        .await
        .map_err(|_| "database: no answer to SELECT 1 within 1 s".to_owned())?
        .map_err(unavailable)?;
    if let Some(failure) = other_migrations(db).await.map_err(unavailable)? {
        return Err(failure);
    }

    Jobs::read(db).await.map_err(unavailable)
}

fn unavailable(err: StoreError) -> String {
    tracing::warn!(error = ?err, "the readiness check cannot read the database");
    "database: unavailable".to_owned()
}
