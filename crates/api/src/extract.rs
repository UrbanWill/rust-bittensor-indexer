//! What a handler reads from the request's path and query.

use crate::ApiError;
use axum::extract::{FromRequestParts, Path, Query};
use axum::http::request::Parts;
use bt_domain::Hotkey;
use serde::de::DeserializeOwned;

/// The path parameters, parsed into `T`. A path that does not parse answers 400 as a problem
/// body, where axum's `Path` answers in plain text.
pub struct ApiPath<T>(pub T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for ApiPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(ApiPath(value)),
            Err(rejection) if rejection.status().is_client_error() => {
                Err(ApiError::BadRequest(rejection.body_text()))
            }
            // The route's template and `T` disagree, which no client can cause.
            Err(rejection) => Err(ApiError::Internal(Box::new(rejection))),
        }
    }
}

/// The query parameters, parsed into `T`. A query that does not parse answers 400 as a problem
/// body, where axum's `Query` answers in plain text.
pub struct ApiQuery<T>(pub T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(ApiQuery(value)),
            Err(rejection) => Err(ApiError::BadRequest(rejection.body_text())),
        }
    }
}

/// The `{hotkey}` of the path. A string that is not an SS58 address with prefix 42 answers 400.
pub struct HotkeyPath(pub Hotkey);

impl<S: Send + Sync> FromRequestParts<S> for HotkeyPath {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let ApiPath(text) = ApiPath::<String>::from_request_parts(parts, state).await?;

        Hotkey::from_ss58(&text).map(HotkeyPath).ok_or_else(|| {
            ApiError::BadRequest("the hotkey is not an SS58 address with prefix 42".to_owned())
        })
    }
}
