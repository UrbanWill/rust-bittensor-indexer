//! `GET /status`: where each job is, from the `checkpoint` and `chain_head` tables.

use super::ready::{Jobs, other_migrations};
use crate::{ApiError, AppState};
use axum::Json;
use axum::extract::State;
use bt_domain::{BlockNumber, Checkpoint, Head, Mode, Timestamp, progress_of};
use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;
use utoipa::openapi::schema::{ObjectBuilder, OneOfBuilder, Schema, Type};

/// The body of `GET /status`. Every key is always present. A value that cannot be measured is
/// `null`.
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct StatusDto {
    /// The head the tracker last wrote. `null` before its first write.
    #[schema(required = true)]
    pub chain: Option<ChainDto>,
    /// Whether `/readyz` would answer 200: the database holds the migrations of this binary,
    /// and every job that `ingest` runs follows the head. A short history does not count.
    pub ready: bool,
    /// One line per failure of the readiness check, such as
    /// `"epochs: backfill, 41345 blocks behind"`. Empty when `ready`.
    pub not_ready: Vec<String>,
    /// The jobs that `jobs.<name>.enabled` turns off, ordered by name. `ingest` does not run
    /// them, and `ready` does not count them. One of them has an entry in `workers` only when
    /// it ran before.
    pub disabled: Vec<String>,
    /// One entry per `checkpoint` row, ordered by worker.
    pub workers: Vec<WorkerDto>,
}

/// The `chain_head` row.
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct ChainDto {
    /// The newest finalized block.
    #[schema(value_type = u32)]
    pub finalized_block: BlockNumber,
    /// Its chain time, such as `"2026-11-12T16:10:12Z"`.
    #[schema(value_type = String, format = DateTime)]
    pub finalized_time: Timestamp,
}

/// One job's `checkpoint` row, with its progress measured against its schedule.
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct WorkerDto {
    /// The job's name, such as `"prices"`.
    pub worker: String,
    /// Whether `ingest` runs the job. `false` when `jobs.<name>.enabled` turns it off, and
    /// the row then stays where the job stopped.
    pub enabled: bool,
    /// `"backfill"` while the job is behind the head by the rule of `/readyz`, and `"live"`
    /// otherwise. Derived from `last_block` and the head, so `null` when `lag_blocks` is.
    #[schema(schema_with = mode_schema, required = true)]
    pub mode: Option<Mode>,
    /// The `jobs.<name>.start` setting that gave `start_block`, such as `"window:31d"` or
    /// `"head"`. `null` for a row from before the setting was stored.
    #[schema(required = true)]
    pub start: Option<String>,
    /// Where the job's history starts.
    #[schema(value_type = u32)]
    pub start_block: BlockNumber,
    /// Seconds of chain time from the first block the job committed to `last_block`. A yield
    /// is `null` while the history of its job is under 7 days, and its window is whole at 30
    /// days. `null` while one of the two times is not known: before the first commit, after
    /// `checkpoint set` until the next commit, and for a row that holds no time for its first
    /// block.
    #[schema(required = true)]
    pub history_seconds: Option<u64>,
    /// The last block committed. `null` before the first commit.
    #[schema(value_type = Option<u32>, required = true)]
    pub last_block: Option<BlockNumber>,
    /// The chain time of `last_block`. `null` before the first commit, and after
    /// `checkpoint set` until the next commit.
    #[schema(value_type = Option<String>, format = DateTime, required = true)]
    pub last_block_time: Option<Timestamp>,
    /// The finalized head when `last_block` was committed. `null` before the first commit.
    #[schema(value_type = Option<u32>, required = true)]
    pub target_block: Option<BlockNumber>,
    /// Blocks from `last_block` to the newest block the schedule selects at or below the head.
    /// `null` without a head, or for a worker the schedule table lacks.
    #[schema(required = true)]
    pub lag_blocks: Option<u32>,
    /// The share of the job's range committed, to one decimal. `null` when `lag_blocks` is.
    #[schema(required = true)]
    pub percent_done: Option<f64>,
    /// Blocks of chain covered per second.
    pub blocks_per_sec: f32,
    /// Seconds the backfill needs at its current rate. `null` in live mode, at rate 0, and when
    /// `lag_blocks` is `null`.
    #[schema(required = true)]
    pub eta_seconds: Option<u64>,
    /// When the last commit happened.
    #[schema(value_type = String, format = DateTime)]
    pub last_commit_time: Timestamp,
    /// Whole seconds since the last commit, 0 for a commit ahead of this server's clock.
    pub last_commit_age_seconds: u64,
}

/// Where each job is, how much history it holds, and whether `/readyz` would answer 200.
#[utoipa::path(
    get,
    path = "/status",
    tag = "ops",
    responses(
        (status = 200, description = "Every job's checkpoint and the chain head", body = StatusDto),
    ),
)]
pub(super) async fn status(State(s): State<AppState>) -> Result<Json<StatusDto>, ApiError> {
    let other_migrations = other_migrations(&s.ops_db).await?;
    let jobs = Jobs::read(&s.ops_db).await?;
    let not_ready = match other_migrations {
        Some(failure) => vec![failure],
        None => jobs.not_ready(),
    };

    Ok(Json(StatusDto::new(jobs, not_ready, Utc::now())))
}

fn mode_schema() -> Schema {
    let named = ObjectBuilder::new()
        .schema_type(Type::String)
        .enum_values(Some(Mode::ALL.map(Mode::as_str)));
    Schema::OneOf(
        OneOfBuilder::new()
            .item(ObjectBuilder::new().schema_type(Type::Null))
            .item(named)
            .build(),
    )
}

impl StatusDto {
    fn new(jobs: Jobs, not_ready: Vec<String>, now: DateTime<Utc>) -> StatusDto {
        let Jobs {
            head,
            checkpoints,
            disabled,
        } = jobs;
        let workers = checkpoints
            .iter()
            .map(|cp| {
                let enabled = !disabled.iter().any(|job| job.as_str() == cp.worker);
                WorkerDto::new(cp, enabled, head, now)
            })
            .collect();

        StatusDto {
            chain: head.map(|head| ChainDto {
                finalized_block: head.number,
                finalized_time: head.ts,
            }),
            ready: not_ready.is_empty(),
            not_ready,
            disabled: disabled.iter().map(|job| job.as_str().to_owned()).collect(),
            workers,
        }
    }
}

impl WorkerDto {
    fn new(cp: &Checkpoint, enabled: bool, head: Option<Head>, now: DateTime<Utc>) -> WorkerDto {
        let progress = head.and_then(|head| progress_of(cp, head.number));
        let age = now.signed_duration_since(cp.updated_at.0).num_seconds();

        WorkerDto {
            worker: cp.worker.clone(),
            enabled,
            mode: progress.map(|p| p.mode),
            start: cp.start.map(|start| start.to_string()),
            start_block: cp.start_block,
            history_seconds: cp.history().map(|history| history.as_secs()),
            last_block: cp.committed(),
            last_block_time: cp.last_block_ts,
            target_block: cp.target_block,
            lag_blocks: progress.map(|p| p.lag),
            percent_done: progress.map(|p| (p.percent_done * 10.0).round() / 10.0),
            blocks_per_sec: cp.blocks_per_sec,
            eta_seconds: progress.and_then(|p| p.eta_secs()),
            last_commit_time: cp.updated_at,
            last_commit_age_seconds: u64::try_from(age).unwrap_or(0),
        }
    }
}
