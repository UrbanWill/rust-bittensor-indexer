//! `GET /readyz`, and the `bt_api_ready` gauge that follows it.

use crate::AppState;
use crate::error::{Problem, problem};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bt_domain::{Checkpoint, Head, readiness};
use bt_store::StoreError;
use std::time::Duration;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

const GAUGE_PERIOD: Duration = Duration::from_secs(10);

/// 200 when the database answers and every compat job is ready. Otherwise 503, whose problem
/// `detail` lists each failure, separated by `; `.
#[utoipa::path(
    get,
    path = "/readyz",
    tag = "ops",
    responses(
        (status = 200, description = "The database answers and every compat job is ready"),
        (status = 503, description = "The database does not answer, or a compat job is not \
            ready. `detail` lists each failure, separated by `; `", body = Problem,
            content_type = "application/problem+json"),
    ),
)]
pub(super) async fn readyz(State(s): State<AppState>) -> Response {
    match check(&s).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(reasons) => problem(StatusCode::SERVICE_UNAVAILABLE, &reasons.join("; ")),
    }
}

/// Sets `bt_api_ready` to 1 when `/readyz` would answer 200 and to 0 otherwise, every
/// `GAUGE_PERIOD`, until `token` is cancelled.
pub async fn refresh_ready_gauge(state: AppState, token: CancellationToken) {
    let mut every = tokio::time::interval(GAUGE_PERIOD);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let refresh = async {
            every.tick().await;
            check(&state).await.is_ok()
        };
        tokio::select! {
            () = token.cancelled() => return,
            ready = refresh => metrics::gauge!("bt_api_ready").set(u8::from(ready)),
        }
    }
}

/// Whether the jobs are ready at `head`, with one line per failure, such as
/// `epochs: backfill, 41345 blocks behind`. `/status` and `/readyz` both answer from it.
pub(super) fn jobs_ready(
    head: Option<Head>,
    checkpoints: &[Checkpoint],
    s: &AppState,
) -> Result<(), Vec<String>> {
    let head = head.ok_or_else(|| vec!["chain: no finalized head yet".to_owned()])?;

    readiness(
        checkpoints,
        head.number,
        s.config.max_lag_blocks,
        s.basket_floor,
    )
    .map_err(|jobs| jobs.iter().map(ToString::to_string).collect())
}

async fn check(s: &AppState) -> Result<(), Vec<String>> {
    let (head, checkpoints) = read(s)
        .await
        .map_err(|reason| vec![format!("database: {reason}")])?;

    jobs_ready(head, &checkpoints, s)
}

async fn read(s: &AppState) -> Result<(Option<Head>, Vec<Checkpoint>), &'static str> {
    tokio::time::timeout(PROBE_TIMEOUT, s.ops_db.ping())
        .await
        .map_err(|_| "no answer to SELECT 1 within 1 s")?
        .map_err(unavailable)?;
    let head = s.ops_db.chain_head().await.map_err(unavailable)?;
    let checkpoints = s.ops_db.checkpoints().await.map_err(unavailable)?;

    Ok((head, checkpoints))
}

fn unavailable(err: StoreError) -> &'static str {
    tracing::warn!(error = ?err, "the readiness check cannot read the database");
    "unavailable"
}
