//! What a request answers when it fails.

use axum::Json;
use axum::http::header::{CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bt_domain::{Disposition, HasDisposition};
use bt_store::StoreError;
use serde::Serialize;
use utoipa::ToSchema;

/// Why a request failed. The response carries only the message, never the source.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// The request's path or query does not parse. The message says why.
    #[error("{0}")]
    BadRequest(String),
    /// Nothing is served under that name.
    #[error("{resource} not found")]
    NotFound {
        /// What was looked for, such as `"route"`.
        resource: &'static str,
    },
    /// The route exists and has no handler for the request's method.
    #[error("method not allowed")]
    MethodNotAllowed,
    /// As many compat requests as `api.max_concurrent_requests` allows are already running.
    #[error("server overloaded")]
    Overloaded,
    /// The request ran past the request timeout.
    #[error("request timed out")]
    Timeout,
    /// The database is down, the pool is exhausted, or a query ran past `statement_timeout`.
    #[error("database unavailable")]
    Unavailable(#[source] StoreError),
    /// Any other failure.
    #[error("internal error")]
    Internal(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl From<StoreError> for ApiError {
    /// A missing row is `NotFound`, and a failure the store would retry is `Unavailable`.
    /// Everything else is `Internal`.
    fn from(err: StoreError) -> Self {
        match (&err, err.disposition()) {
            (StoreError::NotFound, _) => Self::NotFound { resource: "row" },
            (_, Disposition::Retry) => Self::Unavailable(err),
            (_, Disposition::StopJob | Disposition::StopProcess) => Self::Internal(Box::new(err)),
        }
    }
}

impl IntoResponse for ApiError {
    /// The problem body for the variant's status, with `Retry-After: 1` on a 503. The source of
    /// an `Unavailable` or an `Internal` goes to the log, where the operator finds why the
    /// request failed.
    fn into_response(self) -> Response {
        let status = match &self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::Overloaded => StatusCode::SERVICE_UNAVAILABLE,
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Unavailable(source) => {
                tracing::error!(error = ?source, "a request failed: {self}");
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::Internal(source) => {
                tracing::error!(error = ?source, "a request failed: {self}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };

        let mut response = problem(status, &self.to_string());
        if status == StatusCode::SERVICE_UNAVAILABLE {
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}

/// An RFC 9457 problem body.
#[derive(Serialize, ToSchema)]
pub(crate) struct Problem<'a> {
    /// What went wrong, such as `"database unavailable"`.
    detail: &'a str,
    /// The HTTP status.
    status: u16,
    /// The status's reason phrase, such as `"Service Unavailable"`.
    title: &'static str,
    /// Always `"about:blank"`.
    r#type: &'static str,
}

/// A response with `status` and an `application/problem+json` body whose `detail` is `detail`.
pub fn problem(status: StatusCode, detail: &str) -> Response {
    let body = Problem {
        detail,
        status: status.as_u16(),
        title: status.canonical_reason().unwrap_or_default(),
        r#type: "about:blank",
    };

    (
        status,
        [(
            CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        )],
        Json(body),
    )
        .into_response()
}
