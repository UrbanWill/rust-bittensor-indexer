//! What a handler reads from the request's path and query.

use crate::ApiError;
use axum::extract::{FromRequestParts, Path, Query};
use axum::http::request::Parts;
use bt_domain::{Hotkey, NetUid};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeSet;
use std::str::FromStr;
use url::form_urlencoded;
use utoipa::IntoParams;
use utoipa::openapi::path::ParameterIn;

/// The one parameter of the path, named `name`, as the text the client sent. A path that does
/// not decode answers 400 as a problem body, where axum's `Path` answers in plain text.
async fn path_text<S: Send + Sync>(
    parts: &mut Parts,
    state: &S,
    name: &str,
) -> Result<String, ApiError> {
    match Path::<String>::from_request_parts(parts, state).await {
        Ok(Path(text)) => Ok(text),
        Err(rejection) if rejection.status().is_client_error() => Err(ApiError::invalid(
            name,
            format!("the {name} is not valid UTF-8 once percent-decoded"),
        )),
        // The route's template has no single parameter, which no client can cause.
        Err(rejection) => Err(ApiError::Internal(Box::new(rejection))),
    }
}

/// The query parameters, parsed into `T`. A parameter that `T` does not document, a parameter
/// given twice, or a query that does not parse answers 400 as a problem body. axum's `Query`
/// ignores the first two and answers the third in plain text.
pub(crate) struct ApiQuery<T>(pub T);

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
                return Err(ApiError::invalid(
                    name.clone(),
                    unknown_parameter(&name, &taken),
                ));
            }
            if !seen.insert(name.clone()) {
                let detail = format!("the query parameter {name} is given more than once");
                return Err(ApiError::invalid(name, detail));
            }
        }

        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(ApiQuery(value)),
            Err(rejection) => Err(ApiError::invalid("query", rejection.body_text())),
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
pub(crate) struct NoQuery {}

/// The `{netuid}` of the path. Anything but the decimal digits of a number from 0 to 65535
/// answers 400.
pub(crate) struct NetuidPath(pub NetUid);

impl<S: Send + Sync> FromRequestParts<S> for NetuidPath {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let text = path_text(parts, state, "netuid").await?;

        whole_number(&text)
            .map(|netuid| NetuidPath(NetUid::new(netuid)))
            .ok_or_else(|| {
                ApiError::invalid("netuid", "the netuid is not a whole number from 0 to 65535")
            })
    }
}

/// `text` as a number, when it is only decimal digits. `str::parse` also takes a leading `+`,
/// which the documented pattern `^[0-9]+$` does not.
pub(crate) fn whole_number<T: FromStr>(text: &str) -> Option<T> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

/// The schema of a hotkey: an SS58 address with prefix 42, which is 48 base58 characters
/// starting with `5`.
pub(crate) struct Ss58Address;

impl utoipa::PartialSchema for Ss58Address {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::schema::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .pattern(Some("^5[1-9A-HJ-NP-Za-km-z]{47}$"))
            .description(Some("An SS58 address with prefix 42"))
            .examples([serde_json::json!(
                "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
            )])
            .into()
    }
}

impl utoipa::ToSchema for Ss58Address {}

/// The `{hotkey}` of the path. A string that is not an SS58 address with prefix 42 answers 400.
pub(crate) struct HotkeyPath(pub Hotkey);

impl<S: Send + Sync> FromRequestParts<S> for HotkeyPath {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let text = path_text(parts, state, "hotkey").await?;

        Hotkey::from_ss58(&text).map(HotkeyPath).ok_or_else(|| {
            ApiError::invalid("hotkey", "the hotkey is not an SS58 address with prefix 42")
        })
    }
}
