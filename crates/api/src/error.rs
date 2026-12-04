//! What a handler answers when it fails.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bt_domain::{Disposition, HasDisposition};
use bt_store::StoreError;

/// Why a request failed. The response carries only the message, never the source.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// The database is down, the pool is exhausted, or a query ran past `statement_timeout`.
    #[error("database unavailable")]
    Unavailable(#[source] StoreError),
    /// Any other failure.
    #[error("internal error")]
    Internal(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl From<StoreError> for ApiError {
    /// A failure the store would retry is `Unavailable`. Everything else is `Internal`.
    fn from(err: StoreError) -> Self {
        match err.disposition() {
            Disposition::Retry => Self::Unavailable(err),
            Disposition::StopJob | Disposition::StopProcess => Self::Internal(Box::new(err)),
        }
    }
}

impl IntoResponse for ApiError {
    /// 503 for `Unavailable` and 500 for `Internal`, with the message as plain text. The source
    /// goes to the log, where the operator finds why the request failed.
    fn into_response(self) -> Response {
        let status = match &self {
            Self::Unavailable(source) => {
                tracing::warn!(error = ?source, "a request failed: {self}");
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::Internal(source) => {
                tracing::error!(error = ?source, "a request failed: {self}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };

        (status, self.to_string()).into_response()
    }
}
