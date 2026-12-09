//! `GET /healthz`.

use axum::http::StatusCode;

/// Whether the process answers. It reads nothing, so a busy database does not fail it.
#[utoipa::path(
    get,
    path = "/healthz",
    tag = "ops",
    responses((status = 200, description = "The process answers")),
)]
pub(super) async fn healthz() -> StatusCode {
    StatusCode::OK
}
