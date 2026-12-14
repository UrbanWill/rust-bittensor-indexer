use crate::cache::Body;
use crate::envelope::AsOf;
use crate::resource::{Resource, Version};
use crate::{ApiError, AppState};
use axum::extract::FromRequestParts;
use axum::http::header::{
    ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, ETAG, IF_NONE_MATCH, VARY,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bt_domain::{Checkpoint, Timestamp};
use chrono::Utc;
use serde::Serialize;
use std::convert::Infallible;
use std::hash::{DefaultHasher, Hash, Hasher};

pub(crate) struct Asked {
    held: Vec<HeaderValue>,
    gzip: bool,
}

impl<S: Sync> FromRequestParts<S> for Asked {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        Ok(Asked {
            held: parts
                .headers
                .get_all(IF_NONE_MATCH)
                .iter()
                .cloned()
                .collect(),
            gzip: reads_gzip(&parts.headers),
        })
    }
}

impl Asked {
    /// `If-None-Match` compares weakly (RFC 9110), so a `W/` in front of either tag does not count.
    fn holds(&self, tag: &str) -> bool {
        fn opaque(tag: &str) -> &str {
            let tag = tag.trim();
            tag.strip_prefix("W/").unwrap_or(tag)
        }

        self.held
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|held| opaque(held) == opaque(tag))
    }
}

/// Whether `Accept-Encoding` takes gzip, by the rule of `CompressionLayer`: gzip is listed with
/// a quality above 0, and `identity` is not listed with a higher one.
fn reads_gzip(headers: &HeaderMap) -> bool {
    let listed = |name: &str| {
        headers
            .get_all(ACCEPT_ENCODING)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .filter_map(|coding| {
                let (coding, quality) = match coding.split_once(';') {
                    Some((coding, quality)) => (coding, thousandths(quality)?),
                    None => (coding, 1_000),
                };
                coding.trim().eq_ignore_ascii_case(name).then_some(quality)
            })
            .max()
    };
    let gzip = listed("gzip").max(listed("x-gzip")).unwrap_or(0);

    gzip > 0 && gzip >= listed("identity").unwrap_or(0)
}

fn thousandths(parameter: &str) -> Option<u16> {
    let (name, value) = parameter.split_once('=')?;
    let quality: f32 = value.trim().parse().ok()?;
    let in_range = name.trim().eq_ignore_ascii_case("q") && (0.0..=1.0).contains(&quality);

    #[expect(
        clippy::as_conversions,
        reason = "a quality from 0 to 1 rounds to a whole number of thousandths from 0 to 1000"
    )]
    in_range.then(|| (quality * 1_000.0).round() as u16)
}

const API_DOCUMENT: &str = include_str!("../../../openapi.json");

/// `DefaultHasher::new` has a fixed key, so every process of one build gives the same tag for the
/// same rows.
pub(crate) fn build(commit: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    (env!("CARGO_PKG_VERSION"), API_DOCUMENT, commit).hash(&mut hasher);
    hasher.finish()
}

/// Weak, because the same tag goes with the JSON and with its gzip.
fn tag(build: u64, resource: Resource, version: &Version) -> String {
    let mut hasher = DefaultHasher::new();
    (build, resource, version).hash(&mut hasher);

    format!("W/\"{:016x}\"", hasher.finish())
}

pub(crate) struct Reading {
    pub(crate) checkpoints: Vec<Checkpoint>,
    pub(crate) as_of: AsOf,
}

pub(crate) async fn answer<T, F>(
    s: &AppState,
    resource: Resource,
    asked: &Asked,
    read: impl FnOnce(Reading) -> F,
) -> Result<Response, ApiError>
where
    T: Serialize,
    F: Future<Output = Result<T, ApiError>>,
{
    let checkpoints = s.db.checkpoints().await?;
    let (version, fresh_secs) = resource.freshness(&checkpoints, Timestamp(Utc::now()));
    let tag = tag(s.build, resource, &version);
    let validators = [
        (ETAG, tag.clone()),
        (CACHE_CONTROL, format!("public, max-age={fresh_secs}")),
        (VARY, ACCEPT_ENCODING.as_str().to_owned()),
    ];
    if asked.holds(&tag) {
        return Ok((StatusCode::NOT_MODIFIED, validators).into_response());
    }

    let read_rows = || {
        let as_of = resource.as_of(&checkpoints);
        read(Reading { checkpoints, as_of })
    };
    let body = s
        .cache
        .body(resource, &version, asked.gzip, read_rows)
        .await?;
    if asked.holds("*") {
        return Ok((StatusCode::NOT_MODIFIED, validators).into_response());
    }

    let json_type = (CONTENT_TYPE, "application/json");
    Ok(match body {
        Body::Gzip(gzip) => {
            (validators, [json_type, (CONTENT_ENCODING, "gzip")], gzip).into_response()
        }
        Body::Json(json) => (validators, [json_type], json).into_response(),
    })
}
