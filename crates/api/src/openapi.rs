//! The OpenAPI document of the routes, which `/openapi.json` serves, `/docs` renders, and
//! `openapi.json` at the repository root holds. `/metrics` serves on its own port and is not in it.

use crate::{ApiConfig, AppState, documented, v1};
use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "bt-indexer",
        description = "The data routes under `/v1`, and the operational routes."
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

/// The document as `bt-indexer openapi` prints it: pretty JSON with a trailing newline. Every map
/// in it is ordered by key, so the same handlers always print the same bytes.
pub fn openapi_json() -> Result<String, serde_json::Error> {
    let doc = documented(v1::routes(), &ApiConfig::default()).into_openapi();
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
        let (router, doc) = documented(v1::routes(), &ApiConfig::default()).split_for_parts();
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
