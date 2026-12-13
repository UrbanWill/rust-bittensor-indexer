//! The layers around the routes: one stack for every route, and one that sheds load for the
//! data routes only.

use crate::{ApiConfig, ApiError};
use axum::BoxError;
use axum::error_handling::HandleErrorLayer;
use axum::extract::{MatchedPath, Request};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::Route;
use std::any::Any;
use std::convert::Infallible;
use std::time::Instant;
use tower::limit::GlobalConcurrencyLimitLayer;
use tower::timeout::TimeoutLayer;
use tower::{Layer, Service, ServiceBuilder};
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{self, CorsLayer};
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

/// The layers of the data routes. At most `cfg.max_concurrent_requests` requests run at once
/// across every route under it, the next one answers 503 at once, and one that runs past
/// `cfg.request_timeout` answers 504. `ApiConfig::validate` holds that count to what the pool serves,
/// so that requests do not queue on the pool behind the limit.
pub(crate) fn shed(
    cfg: &ApiConfig,
) -> impl Layer<
    Route,
    Service: Service<Request, Response = Response, Error = Infallible, Future: Send + 'static>
                 + Clone
                 + Send
                 + Sync
                 + 'static,
> + Clone
+ Send
+ Sync
+ 'static {
    ServiceBuilder::new()
        .layer(HandleErrorLayer::new(middleware_error))
        .layer(TimeoutLayer::new(cfg.request_timeout))
        .load_shed()
        .layer(GlobalConcurrencyLimitLayer::new(
            cfg.max_concurrent_requests,
        ))
}

/// The layers of every route.
pub(crate) fn common() -> impl Layer<
    Route,
    Service: Service<Request, Response = Response, Error = Infallible, Future: Send + 'static>
                 + Clone
                 + Send
                 + Sync
                 + 'static,
> + Clone
+ Send
+ Sync
+ 'static {
    ServiceBuilder::new()
        .map_response(IntoResponse::into_response)
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(request_span)
                .on_failure(()),
        )
        .layer(axum::middleware::from_fn(http_metrics))
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(
            CorsLayer::new()
                .allow_origin(cors::Any)
                .allow_methods([Method::GET, Method::HEAD])
                .allow_headers(cors::Any)
                .expose_headers(cors::Any),
        )
        .layer(CatchPanicLayer::custom(panic_response))
        .layer(CompressionLayer::new())
}

/// The `info` span of a request. A line that the request logs carries its `method`, its
/// `route` template, and the `request_id` it answers with in `x-request-id`.
fn request_span(req: &Request) -> tracing::Span {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or("unmatched", MatchedPath::as_str);
    let request_id = req
        .headers()
        .get("x-request-id")
        .and_then(|id| id.to_str().ok());
    tracing::info_span!(
        "request",
        method = method_label(req.method()),
        route,
        request_id
    )
}

/// What a request answers when a layer of `shed` fails it before or instead of its handler.
async fn middleware_error(err: BoxError) -> ApiError {
    if err.is::<tower::load_shed::error::Overloaded>() {
        ApiError::Overloaded
    } else if err.is::<tower::timeout::error::Elapsed>() {
        ApiError::Timeout
    } else {
        ApiError::Internal(err)
    }
}

/// The 500 for a handler that panicked. The panic message goes to the log with it.
fn panic_response(payload: Box<dyn Any + Send + 'static>) -> Response {
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("the payload is not a string");

    ApiError::Internal(format!("handler panicked: {message}").into()).into_response()
}

/// Counts the request and records how long it took, by route template, so that a path with a
/// netuid or a hotkey in it does not make a time series of its own.
async fn http_metrics(req: Request, next: Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or("unmatched", MatchedPath::as_str)
        .to_owned();
    let method = method_label(req.method());
    let started = Instant::now();

    let response = next.run(req).await;

    metrics::histogram!("bt_http_request_seconds", "route" => route.clone(), "method" => method)
        .record(started.elapsed());
    metrics::counter!(
        "bt_http_requests_total",
        "route" => route,
        "method" => method,
        "status" => response.status().as_u16().to_string(),
    )
    .increment(1);

    response
}

/// The `method` label. A client can send any token as the method, so one that HTTP does not
/// define is `other`.
fn method_label(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::PATCH => "PATCH",
        Method::OPTIONS => "OPTIONS",
        Method::CONNECT => "CONNECT",
        Method::TRACE => "TRACE",
        _ => "other",
    }
}
