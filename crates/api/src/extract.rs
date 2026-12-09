//! What a handler reads from the request's path.

use crate::ApiError;
use axum::extract::{FromRequestParts, Path};
use axum::http::request::Parts;
use bt_domain::Hotkey;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};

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

/// The hotkey in the path of a compat route. A string that is not an SS58 address with prefix
/// 42 is `None`, which the route answers with `200 []` as the squid does. A 400 there would
/// become a 502 at tao-data-api.
pub struct CompatHotkey(pub Option<Hotkey>);

impl<'de> Deserialize<'de> for CompatHotkey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;

        Ok(CompatHotkey(Hotkey::from_ss58(&text)))
    }
}
