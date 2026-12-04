//! `GET /healthz`.

use axum::http::StatusCode;

/// 200 while the process runs. It reads neither the database nor the node, so a restart is
/// never triggered by what the jobs or the database do.
pub(super) async fn healthz() -> StatusCode {
    StatusCode::OK
}
