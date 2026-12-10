//! The HTTP side of the diff: the squid's API and our own, fetched the same way.
//!
//! Both URLs are kept out of every error and every output. The squid's is the operator's secret,
//! and ours is handled the same way so that no path needs to tell them apart.

use super::compare::Reply;
use clap::builder::TypedValueParser;
use clap::error::ErrorKind;
use serde_json::Value;
use std::error::Error as _;
use std::ffi::OsStr;
use std::time::Duration;
use url::Url;

const TIMEOUT: Duration = Duration::from_secs(30);
const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

/// Parses a URL flag. Its error leaves the value out, unlike clap's own.
#[derive(Clone)]
pub struct SecretUrl(pub &'static str);

impl TypedValueParser for SecretUrl {
    type Value = Url;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        _arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<Url, clap::Error> {
        value
            .to_str()
            .and_then(|s| Url::parse(s).ok())
            .ok_or_else(|| {
                clap::Error::raw(
                    ErrorKind::ValueValidation,
                    format!("{} is not a valid URL. The value is not shown.\n", self.0),
                )
                .with_cmd(cmd)
            })
    }
}

/// Where a route's rows sit in its body.
#[derive(Clone, Copy, Debug)]
pub enum Body {
    /// The body is the array of rows.
    Array,
    /// The body is an object, and this key holds the array of rows.
    Field(&'static str),
}

/// One side's API.
pub struct Api {
    client: reqwest::Client,
    base: Url,
}

impl Api {
    /// The API at `base`.
    pub fn new(base: Url) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(USER_AGENT)
            .build()
            .map_err(reqwest::Error::without_url)?;

        Ok(Api { client, base })
    }

    /// The rows of `GET <base>/<path>`, found in its body as `body` says, or how it answered
    /// instead.
    pub async fn rows(&self, path: &str, body: Body) -> Result<Vec<Value>, Reply> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| Reply::Failed("the base URL cannot take a path".to_owned()))?
            .pop_if_empty()
            .extend(path.split('/'));

        let response = self.client.get(url).send().await.map_err(failed)?;
        let status = response.status();
        if status != reqwest::StatusCode::OK {
            return Err(Reply::Http(status.as_u16()));
        }

        match (body, response.json().await.map_err(failed)?) {
            (Body::Array, Value::Array(rows)) => Ok(rows),
            (Body::Field(key), Value::Object(mut fields)) => match fields.remove(key) {
                Some(Value::Array(rows)) => Ok(rows),
                _ => Err(Reply::Failed(format!("the body has no `{key}` array"))),
            },
            (Body::Array, _) => Err(Reply::Failed("the body is not an array".to_owned())),
            (Body::Field(_), _) => Err(Reply::Failed("the body is not an object".to_owned())),
        }
    }
}

/// How a request failed, as a fixed text for each kind of failure. No text of the error or of
/// its sources is printed, because a TLS error names the host it expected.
fn failed(err: reqwest::Error) -> Reply {
    let text = if err.is_timeout() {
        "timed out".to_owned()
    } else if err.is_connect() {
        let io_kind = std::iter::successors(err.source(), |&cause| cause.source())
            .find_map(|cause| cause.downcast_ref::<std::io::Error>())
            .map(std::io::Error::kind);
        match io_kind {
            Some(kind) => format!("could not connect, {kind}"),
            None => "could not connect".to_owned(),
        }
    } else if err.is_decode() {
        "the body is not JSON".to_owned()
    } else if err.is_body() {
        "the body could not be read".to_owned()
    } else if err.is_request() {
        "the request could not be sent".to_owned()
    } else {
        "the request failed".to_owned()
    };

    Reply::Failed(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_url_error_leaves_the_value_out() {
        let cmd = clap::Command::new("bt-indexer");

        let err = SecretUrl("--indexer")
            .parse_ref(&cmd, None, OsStr::new("not a url s3cr3t"))
            .unwrap_err()
            .to_string();

        assert!(err.contains("--indexer is not a valid URL"), "{err}");
        assert!(!err.contains("s3cr3t"), "{err}");
    }
}
