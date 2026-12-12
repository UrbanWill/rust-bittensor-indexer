//! What a handler reads from the request's path and query.

use crate::ApiError;
use axum::extract::{FromRequestParts, Path, Query};
use axum::http::request::Parts;
use bt_domain::{Hotkey, NetUid};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeSet;
use url::form_urlencoded;
use utoipa::IntoParams;
use utoipa::openapi::path::ParameterIn;

/// The path parameter, as the text the client sent. A path that does not parse answers 400 as
/// a problem body, where axum's `Path` answers in plain text.
struct PathText(String);

impl<S: Send + Sync> FromRequestParts<S> for PathText {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        match Path::<String>::from_request_parts(parts, state).await {
            Ok(Path(text)) => Ok(PathText(text)),
            Err(rejection) if rejection.status().is_client_error() => {
                Err(ApiError::BadRequest(rejection.body_text()))
            }
            // The route's template has no single parameter, which no client can cause.
            Err(rejection) => Err(ApiError::Internal(Box::new(rejection))),
        }
    }
}

/// The query parameters, parsed into `T`. A parameter that `T` does not document, a parameter
/// given twice, or a query that does not parse answers 400 as a problem body. axum's `Query`
/// ignores the first two and answers the third in plain text.
pub struct ApiQuery<T>(pub T);

impl<T: DeserializeOwned + IntoParams + Send, S: Send + Sync> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let taken: Vec<String> = T::into_params(|| Some(ParameterIn::Query))
            .into_iter()
            .map(|param| param.name)
            .collect();
        let mut seen = BTreeSet::new();
        for (name, _) in form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes()) {
            if !taken.iter().any(|taken| *taken == name) {
                return Err(ApiError::BadRequest(unknown_parameter(&name, &taken)));
            }
            if !seen.insert(name.clone()) {
                return Err(ApiError::BadRequest(format!(
                    "the query parameter {name} is given more than once"
                )));
            }
        }

        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(ApiQuery(value)),
            Err(rejection) => Err(ApiError::BadRequest(rejection.body_text())),
        }
    }
}

fn unknown_parameter(name: &str, taken: &[String]) -> String {
    match taken {
        [] => format!("{name} is not a query parameter of this route, which takes none"),
        taken => format!(
            "{name} is not a query parameter of this route, which takes {}",
            taken.join(", ")
        ),
    }
}

/// The query of a route that takes no query parameter.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct NoQuery {}

/// The `{netuid}` of the path. Anything but the decimal digits of a number from 0 to 65535
/// answers 400.
pub struct NetuidPath(pub NetUid);

impl<S: Send + Sync> FromRequestParts<S> for NetuidPath {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let PathText(text) = PathText::from_request_parts(parts, state).await?;

        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse::<u16>().ok())
            .flatten()
            .map(|netuid| NetuidPath(NetUid::new(netuid)))
            .ok_or_else(|| {
                ApiError::BadRequest("the netuid is not a whole number from 0 to 65535".to_owned())
            })
    }
}

/// The `{hotkey}` of the path. A string that is not an SS58 address with prefix 42 answers 400.
pub struct HotkeyPath(pub Hotkey);

impl<S: Send + Sync> FromRequestParts<S> for HotkeyPath {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let PathText(text) = PathText::from_request_parts(parts, state).await?;

        Hotkey::from_ss58(&text).map(HotkeyPath).ok_or_else(|| {
            ApiError::BadRequest("the hotkey is not an SS58 address with prefix 42".to_owned())
        })
    }
}
