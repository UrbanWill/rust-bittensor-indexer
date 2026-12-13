//! How a data route answers: with a validator from the version of its rows, with 304 for a
//! client that holds that version, and with a body that is encoded once for each version.

use crate::envelope::AsOf;
use crate::resource::{Resource, Version};
use crate::{ApiError, AppState};
use axum::body::Bytes;
use axum::extract::FromRequestParts;
use axum::http::header::{
    ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, ETAG, IF_NONE_MATCH, VARY,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bt_domain::{Checkpoint, Timestamp, ToF64};
use chrono::Utc;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde::Serialize;
use std::convert::Infallible;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;

/// What the request says about the answer the client holds and the encodings it reads.
pub(crate) struct Asked {
    /// The values of `If-None-Match`.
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
    /// Whether the client holds the answer that `tag` names, or any answer when `tag` is `*`.
    /// `If-None-Match` compares weakly, so a `W/` in front of either tag does not count.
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

/// The quality of `q=0.5` in thousandths, 500. `None` for anything that is not a quality from
/// 0 to 1.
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

/// The API document of this build. It changes whenever a body changes shape, and a test keeps
/// it current, so it names the encoding without a build script.
const API_DOCUMENT: &str = include_str!("../../../openapi.json");

/// What every `ETag` of a build hashes for the build: the crate version, the API document, and
/// `commit`, the commit the binary was built from.
///
/// The hash has a fixed key, so every process of one build gives the same tag for the same
/// rows, and a client that revalidates at another replica, or after a restart, gets its 304. A
/// build that changes the shape of a body, or how a value is computed, gives other tags, so no
/// client keeps a body of the old build.
pub(crate) fn build(commit: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    (env!("CARGO_PKG_VERSION"), API_DOCUMENT, commit).hash(&mut hasher);
    hasher.finish()
}

/// The `ETag` of `resource` at `version`, from a process of `build`. It is weak, because the
/// same tag goes with the JSON and with its gzip.
fn tag(build: u64, resource: Resource, version: &Version) -> String {
    let mut hasher = DefaultHasher::new();
    (build, resource, version).hash(&mut hasher);

    format!("W/\"{:016x}\"", hasher.finish())
}

/// What a handler reads its rows with.
pub(crate) struct Reading {
    /// The checkpoint rows that gave the answer its version.
    pub(crate) checkpoints: Vec<Checkpoint>,
    /// The `as_of` those rows give, which goes into the body.
    pub(crate) as_of: AsOf,
}

/// Answers a data route for `resource`.
///
/// It reads the checkpoints first, which give the version of the answer. A client that holds
/// that version gets 304, and nothing else is read. Otherwise the body comes from the cache, or
/// from `read`, which gets the checkpoints and the `as_of` they give, and returns the body to
/// encode. The `ETag` and the `as_of` therefore name the same commits. Requests for one
/// resource at one version share one call of `read`: the first makes it, and the others wait for
/// its body. When it fails, the next one in line makes its own. `If-None-Match: *` gets its 304
/// only once the body is read, so a resource that does not exist answers its 404.
///
/// The version is read before the rows. A commit that lands between the two puts newer rows
/// under the older version and the older `as_of`, and a later request with that tag then gets a
/// 200 it did not need. The other order would put older rows under the newer version, and
/// answer 304 for them until the next commit.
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

    let bodies = s.cache.at(resource, &version);
    let mut encoded_here = false;
    let read = bodies
        .json
        .get_or_try_init(|| async {
            encoded_here = true;
            let as_of = resource.as_of(&checkpoints);
            let value = read(Reading { checkpoints, as_of }).await?;
            serde_json::to_vec(&value)
                .map(Bytes::from)
                .map_err(|err| ApiError::Internal(Box::new(err)))
        })
        .await;
    let json = match read {
        Ok(json) => json,
        Err(err) => {
            s.cache.unread(resource, &bodies);
            return Err(err);
        }
    };
    let gzip = if asked.gzip {
        Some(bodies.gzip.get_or_try_init(|| async { gzip(json) }).await?)
    } else {
        None
    };
    s.cache.encoded(resource, &bodies);
    let outcome = if encoded_here { "miss" } else { "hit" };
    metrics::counter!("bt_api_cache_answers_total", "outcome" => outcome).increment(1);
    metrics::gauge!("bt_api_cache_bytes").set(s.cache.bytes().to_f64());
    if asked.holds("*") {
        return Ok((StatusCode::NOT_MODIFIED, validators).into_response());
    }

    let json_type = (CONTENT_TYPE, "application/json");
    Ok(match gzip {
        Some(gzip) => (
            validators,
            [json_type, (CONTENT_ENCODING, "gzip")],
            gzip.clone(),
        )
            .into_response(),
        None => (validators, [json_type], json.clone()).into_response(),
    })
}

fn gzip(body: &[u8]) -> Result<Bytes, ApiError> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(body)
        .and_then(|()| encoder.finish())
        .map(Bytes::from)
        .map_err(|err| ApiError::Internal(Box::new(err)))
}
