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
    /// A value of the request's path or query cannot be read, or the query holds a parameter the
    /// route does not take. `detail` says why, and the handler writes it.
    #[error("{detail}")]
    InvalidParameter {
        /// The parameter, such as `"netuid"` or `"limit"`.
        name: String,
        /// The sentence the client gets.
        detail: String,
    },
    /// Nothing is served under that name.
    #[error("{resource} not found")]
    NotFound {
        /// What was looked for, such as `"route"` or `"subnet"`.
        resource: &'static str,
    },
    /// The route exists and has no handler for the request's method.
    #[error("method not allowed")]
    MethodNotAllowed,
    /// As many data requests as `api.max_concurrent_requests` allows are already running, or
    /// every connection of the pool stayed in use for the pool's acquire timeout.
    #[error("server overloaded")]
    Overloaded,
    /// The request ran past the request timeout.
    #[error("request timed out")]
    Timeout,
    /// The database gave no connection within the pool's acquire timeout, a connection broke, or
    /// a query ran past `statement_timeout`. A pool that is busy is `Overloaded`.
    #[error("database unavailable")]
    Unavailable(#[source] StoreError),
    /// Any other failure.
    #[error("internal error")]
    Internal(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl ApiError {
    /// An `InvalidParameter` for `name`, with `detail` as the sentence the client gets.
    pub(crate) fn invalid(name: impl Into<String>, detail: impl Into<String>) -> ApiError {
        ApiError::InvalidParameter {
            name: name.into(),
            detail: detail.into(),
        }
    }

    fn kind(&self) -> ProblemType {
        match self {
            Self::InvalidParameter { .. } => ProblemType::InvalidParameter,
            Self::NotFound { .. } => ProblemType::NotFound,
            Self::MethodNotAllowed => ProblemType::MethodNotAllowed,
            Self::Overloaded => ProblemType::Overloaded,
            Self::Timeout => ProblemType::Timeout,
            Self::Unavailable(_) => ProblemType::Unavailable,
            Self::Internal(_) => ProblemType::Internal,
        }
    }
}

impl From<StoreError> for ApiError {
    fn from(err: StoreError) -> Self {
        match (&err, err.disposition()) {
            (StoreError::NotFound, _) => Self::NotFound { resource: "row" },
            (StoreError::PoolBusy, _) => Self::Overloaded,
            (_, Disposition::Retry) => Self::Unavailable(err),
            (_, Disposition::StopJob | Disposition::StopProcess) => Self::Internal(Box::new(err)),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // The one line of a failed request. It runs in the request's span, which names the
        // route and the request id. A 503 or a 504 clears once the load or the database
        // recovers, so only a 500, a bug, is an error.
        match &self {
            Self::Internal(source) => tracing::error!(error = ?source, "a request failed: {self}"),
            Self::Unavailable(source) => {
                tracing::warn!(error = ?source, "a request failed: {self}")
            }
            Self::Overloaded | Self::Timeout => tracing::warn!("a request failed: {self}"),
            Self::InvalidParameter { .. } | Self::NotFound { .. } | Self::MethodNotAllowed => {}
        }
        let detail = self.to_string();
        let kind = self.kind();
        let invalid_params = match self {
            Self::InvalidParameter { name, detail } => Some(vec![InvalidParam {
                name,
                reason: detail,
            }]),
            _ => None,
        };

        problem(kind, &detail, invalid_params)
    }
}

/// What went wrong, as the `type` of a problem body. Each kind has one URI, which does not
/// change, so a client branches on it and not on `detail`. The URIs are relative to the server.
///
/// - `/problems/invalid-parameter`: 400. A path or query value cannot be read, or the query
///   holds a parameter the route does not take. `invalid_params` names it.
/// - `/problems/not-found`: 404. No route, subnet, or validator by that name.
/// - `/problems/method-not-allowed`: 405. The route takes `GET` and `HEAD` only.
/// - `/problems/overloaded`: 503 with `Retry-After`. Too many requests run at once.
/// - `/problems/unavailable`: 503 with `Retry-After`. The database does not answer.
/// - `/problems/not-ready`: 503 from `/readyz`. `detail` lists each failed check.
/// - `/problems/timeout`: 504. The request ran past the request timeout.
/// - `/problems/internal`: 500. Anything else. The log holds the cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) enum ProblemType {
    /// 400.
    #[serde(rename = "/problems/invalid-parameter")]
    InvalidParameter,
    /// 404.
    #[serde(rename = "/problems/not-found")]
    NotFound,
    /// 405.
    #[serde(rename = "/problems/method-not-allowed")]
    MethodNotAllowed,
    /// 503, with `Retry-After`.
    #[serde(rename = "/problems/overloaded")]
    Overloaded,
    /// 503, with `Retry-After`.
    #[serde(rename = "/problems/unavailable")]
    Unavailable,
    /// 503 from `/readyz`.
    #[serde(rename = "/problems/not-ready")]
    NotReady,
    /// 504.
    #[serde(rename = "/problems/timeout")]
    Timeout,
    /// 500.
    #[serde(rename = "/problems/internal")]
    Internal,
}

impl ProblemType {
    fn status(self) -> StatusCode {
        match self {
            Self::InvalidParameter => StatusCode::BAD_REQUEST,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::Overloaded | Self::Unavailable | Self::NotReady => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// A client may try again after one second. A probe that is not ready is asked again on
    /// its own schedule.
    fn retry_after(self) -> bool {
        matches!(self, Self::Overloaded | Self::Unavailable)
    }
}

/// An RFC 9457 problem body.
#[derive(Serialize, ToSchema)]
#[schema(examples(json!({
    "detail": "limit must be a whole number from 1 to 1000",
    "invalid_params": [{"name": "limit",
        "reason": "limit must be a whole number from 1 to 1000"}],
    "status": 400, "title": "Bad Request", "type": "/problems/invalid-parameter"
})))]
pub(crate) struct Problem<'a> {
    /// What went wrong, such as `"database unavailable"`, in a sentence for a person. A client
    /// branches on `type`.
    detail: &'a str,
    /// The parameter that cannot be read, with the same sentence as `detail`. Only on
    /// `/problems/invalid-parameter`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    invalid_params: Option<Vec<InvalidParam>>,
    /// The HTTP status.
    status: u16,
    /// The status's reason phrase, such as `"Service Unavailable"`.
    title: &'static str,
    /// The kind of problem.
    r#type: ProblemType,
}

/// One parameter that cannot be read.
#[derive(Serialize, ToSchema)]
pub(crate) struct InvalidParam {
    /// The name of the path or query parameter, such as `"limit"`.
    name: String,
    /// Why it cannot be read.
    reason: String,
}

/// A response of the status of `kind`, with an `application/problem+json` body whose `detail` is
/// `detail`.
pub(crate) fn problem(
    kind: ProblemType,
    detail: &str,
    invalid_params: Option<Vec<InvalidParam>>,
) -> Response {
    let status = kind.status();
    let body = Problem {
        detail,
        invalid_params,
        status: status.as_u16(),
        title: status.canonical_reason().unwrap_or_default(),
        r#type: kind,
    };

    let mut response = (
        status,
        [(
            CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        )],
        Json(body),
    )
        .into_response();
    if kind.retry_after() {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from_static("1"));
    }
    response
}
