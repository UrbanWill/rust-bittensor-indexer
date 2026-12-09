//! What a handler reads from the request's path.

use crate::ApiError;
use axum::extract::{FromRequestParts, Path};
use axum::http::request::Parts;
use serde::de::DeserializeOwned;

/// The path parameters, parsed into `T`. A path that does not parse answers 400 as a problem
/// body, where axum's `Path` answers in plain text.
pub struct ApiPath<T>(pub T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for ApiPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(ApiPath(value)),
            // Any other status means the route's template and `T` disagree, which no client
            // can cause.
            Err(rejection) if rejection.status().is_client_error() => {
                Err(ApiError::BadRequest(rejection.body_text()))
            }
            Err(rejection) => Err(ApiError::Internal(Box::new(rejection))),
        }
    }
}
