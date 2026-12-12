//! The OpenAPI document of the routes, which `/openapi.json` serves, `/docs` renders, and
//! `openapi.json` at the repository root holds. `/metrics` serves on its own port and is not in it.

use crate::{ApiConfig, AppState, documented, v1};
use axum::Router;
use utoipa::OpenApi;
use utoipa::openapi::header::HeaderBuilder;
use utoipa::openapi::response::ResponseBuilder;
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{Content, Ref, RefOr};
use utoipa_axum::router::OpenApiRouter;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "bt-indexer",
        description = "The data routes under `/v1`, and the operational routes. Every error is an \
            RFC 9457 problem body whose `type` names its kind, one of the values of the \
            `ProblemType` schema."
    ),
    servers((url = "/", description = "The server that serves this document")),
    // An empty requirement says that every route is public.
    security(()),
    tags(
        (name = "v1", description = "The data routes. A field or a route can be added. A \
            removal, a rename, or a change of unit needs `/v2`"),
        (name = "ops", description = "Health, readiness, and progress"),
    ),
)]
struct Root;

/// An empty router that carries the document's `info` and `tags`.
pub(crate) fn root() -> OpenApiRouter<AppState> {
    let mut doc = Root::openapi();
    // The derive fills the license from `Cargo.toml`, which names none.
    doc.info.license = None;
    OpenApiRouter::with_openapi(doc)
}

/// The router of `routes` and its document, with what every route shares added to the
/// document by `share`.
pub(crate) fn split(
    routes: OpenApiRouter<AppState>,
) -> (Router<AppState>, utoipa::openapi::OpenApi) {
    let (router, mut doc) = routes.split_for_parts();
    share(&mut doc);
    (router, doc)
}

/// The headers that a layer or `respond::answer` sets, and the failures that any data route
/// can answer, which no handler's attribute names.
///
/// - Every response carries `x-request-id`.
/// - Every 200 and 304 of a data route carries `ETag`, `Cache-Control`, and `Vary`.
/// - Every data route can answer 500, 503 with `Retry-After`, and 504. `/status` can answer
///   500 and 503.
fn share(doc: &mut utoipa::openapi::OpenApi) {
    let string = || ObjectBuilder::new().schema_type(Type::String).build();
    let header = |description: &str| {
        HeaderBuilder::new()
            .schema(Some(string()))
            .description(Some(description))
            .build()
    };
    let problem = || Content::new(Some(Ref::from_schema_name("Problem")));
    let components = doc.components.get_or_insert_with(Default::default);
    for (name, description) in [
        (
            "x-request-id",
            "The id of the request: the client's `x-request-id`, or a UUID when it sent none",
        ),
        (
            "ETag",
            "A weak validator of the answer, such as `W/\"5d1c0e5f9a3b7c21\"`. Send it back in \
             `If-None-Match`",
        ),
        (
            "Cache-Control",
            "`public, max-age=N`. N is the seconds until the rows are due to change, and at \
             least 12",
        ),
        ("Vary", "`accept-encoding`"),
        (
            "Retry-After",
            "`1`: the seconds to wait before the next try",
        ),
    ] {
        components
            .headers
            .insert(name.to_owned(), RefOr::T(header(description)));
    }
    let header_ref = |name: &str| Ref::new(format!("#/components/headers/{name}"));
    let failure = |description: &str, retry: bool| {
        let mut response = ResponseBuilder::new()
            .description(description)
            .content("application/problem+json", problem())
            .header_ref("x-request-id", header_ref("x-request-id"));
        if retry {
            response = response.header_ref("Retry-After", header_ref("Retry-After"));
        }
        RefOr::T(response.build())
    };
    for (name, response) in [
        (
            "Internal",
            failure(
                "Any other failure, of type `/problems/internal`. The log holds the cause, and \
                 the body never does",
                false,
            ),
        ),
        (
            "Unavailable",
            failure(
                "The server runs as many requests as it admits, of type `/problems/overloaded`, \
                 or the database does not answer, of type `/problems/unavailable`",
                true,
            ),
        ),
        (
            "Timeout",
            failure(
                "The request ran past the request timeout, of type `/problems/timeout`",
                false,
            ),
        ),
    ] {
        components.responses.insert(name.to_owned(), response);
    }

    for (path, item) in &mut doc.paths.paths {
        let Some(operation) = item.get.as_mut() else {
            continue;
        };
        let data = path.starts_with("/v1/");
        let shared: &[(&str, &str)] = if data {
            &[
                ("500", "Internal"),
                ("503", "Unavailable"),
                ("504", "Timeout"),
            ]
        } else if path == "/status" {
            &[("500", "Internal"), ("503", "Unavailable")]
        } else {
            &[]
        };
        let responses = &mut operation.responses.responses;
        for (status, name) in shared {
            responses.insert(
                (*status).to_owned(),
                RefOr::Ref(Ref::new(format!("#/components/responses/{name}"))),
            );
        }
        for (status, response) in responses.iter_mut() {
            let RefOr::T(response) = response else {
                continue;
            };
            let mut names = vec!["x-request-id"];
            if data && (status == "200" || status == "304") {
                names.extend(["ETag", "Cache-Control", "Vary"]);
            }
            for name in names {
                response
                    .headers
                    .insert(name.to_owned(), RefOr::Ref(header_ref(name)));
            }
        }
    }
}

/// The document as `bt-indexer openapi` prints it: pretty JSON with a trailing newline. Every map
/// in it is ordered by key, so the same handlers always print the same bytes.
pub fn openapi_json() -> Result<String, serde_json::Error> {
    let (_, doc) = split(documented(v1::routes(), &ApiConfig::default()));
    let mut json = doc.to_pretty_json()?;
    json.push('\n');
    Ok(json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    #[test]
    fn openapi_is_current() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../openapi.json");
        let committed = std::fs::read_to_string(&path).unwrap_or_default();

        assert!(
            committed == openapi_json().unwrap(),
            "{} differs from the document of the handlers. Regenerate it with \
             `cargo run -p bt-indexer -- openapi > openapi.json`",
            path.display()
        );
    }

    /// axum lists no routes, so this reads them from the router's `Debug`, which prints each
    /// path as a quoted string, the routes first and then the fallback's.
    #[test]
    fn the_document_has_every_route_and_only_the_routes() {
        let (router, doc) = split(documented(v1::routes(), &ApiConfig::default()));
        let debug = format!("{router:?}");
        let (routes, _fallback) = debug.split_once("fallback_router").unwrap();

        let served: BTreeSet<&str> = routes
            .split('"')
            .skip(1)
            .step_by(2)
            .filter(|text| text.starts_with('/'))
            .collect();
        let documented: BTreeSet<&str> = doc.paths.paths.keys().map(String::as_str).collect();

        assert_eq!(served, documented);
        assert_eq!(
            documented,
            BTreeSet::from([
                "/healthz",
                "/readyz",
                "/status",
                "/v1/subnets",
                "/v1/subnets/{netuid}",
                "/v1/subnets/{netuid}/stakes",
                "/v1/validators",
                "/v1/validators/{hotkey}",
                "/v1/validators/{hotkey}/stakes",
            ])
        );
    }
}
