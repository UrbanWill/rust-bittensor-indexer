//! Recorded block state for offline tests: the file format, the `Recorder` that writes it, and
//! the `FixtureSource` that serves it.
//!
//! A fixture holds the raw SCALE bytes one `Chain` read fetched at one block. It lives in
//! `<dir>/state/<case>.json`, and the metadata of each spec it needs in `<dir>/metadata/<spec>.scale`.

use bt_domain::{BlockHash, BlockNumber, BlockRef, SpecAt, SpecVersion};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fs;
use std::path::{Path, PathBuf};

use crate::ChainError;

mod recorder;
mod source;
pub use recorder::Recorder;
pub use source::FixtureSource;

/// One recorded block. Every list is sorted, so recording a block twice gives the same file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    /// The block number.
    pub block: u32,
    /// The block hash.
    pub hash: Hex<[u8; 32]>,
    /// The block's two specs.
    pub spec: Specs,
    /// Every key read by `StorageQuery::Keys`, sorted by key.
    pub storage: Vec<Entry>,
    /// Every prefix read by `StorageQuery::Prefix`, sorted by prefix.
    pub prefixes: Vec<Prefix>,
    /// Every runtime API call except the metadata calls, sorted by name, then arguments.
    pub calls: Vec<Call>,
}

/// The two specs of a recorded block, as `SpecAt` holds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Specs {
    /// The spec that executed the block.
    pub executed_by: u32,
    /// The spec the block's own state reports.
    pub state: u32,
}

/// A storage key with its raw value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// The full storage key.
    pub key: Hex<Vec<u8>>,
    /// The SCALE value, or `None` when the node holds no value for the key.
    pub value: Option<Hex<Vec<u8>>>,
}

/// The pages a paged read fetched under one prefix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prefix {
    /// The key prefix.
    pub prefix: Hex<Vec<u8>>,
    /// Each page as the node returned it, in key order. Joined, they are every key under
    /// `prefix` up to where the read stopped, so a reader can cut them again at any page size.
    pub pages: Vec<Vec<Entry>>,
}

/// A runtime API call with its raw result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    /// The `{api}_{method}` name.
    pub name: String,
    /// The SCALE-encoded arguments.
    pub args: Hex<Vec<u8>>,
    /// The SCALE-encoded result.
    pub result: Hex<Vec<u8>>,
}

/// Bytes that read and write as a `0x`-prefixed hex string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hex<B>(pub B);

impl<B: AsRef<[u8]>> Serialize for Hex<B> {
    fn serialize<Z: Serializer>(&self, s: Z) -> Result<Z::Ok, Z::Error> {
        s.serialize_str(&format!("0x{}", hex::encode(&self.0)))
    }
}

impl<'de, B: TryFrom<Vec<u8>>> Deserialize<'de> for Hex<B> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let text = String::deserialize(d)?;
        let digits = text
            .strip_prefix("0x")
            .ok_or_else(|| D::Error::custom("hex without a 0x prefix"))?;
        let bytes = hex::decode(digits).map_err(D::Error::custom)?;
        let len = bytes.len();
        B::try_from(bytes)
            .map(Hex)
            .map_err(|_| D::Error::custom(format!("{len} bytes is the wrong length")))
    }
}

/// Errors from reading or writing fixture files.
#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    /// A fixture file could not be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A fixture file is not valid fixture JSON.
    #[error("{}: {source}", path.display())]
    Json {
        /// The file.
        path: PathBuf,
        /// The cause, naming the field.
        source: serde_json::Error,
    },
    /// Two loaded cases record the same block.
    #[error("two loaded cases record block {0}")]
    Collision(u32),
}

impl Fixture {
    /// Writes the fixture to `<dir>/state/<case>.json`, replacing any file there, and returns the path.
    pub fn save(&self, dir: &Path, case: &str) -> Result<PathBuf, FixtureError> {
        let path = state_path(dir, case);
        let mut json = serde_json::to_string_pretty(self).map_err(|source| FixtureError::Json {
            path: path.clone(),
            source,
        })?;
        json.push('\n');
        create_parent(&path)?;
        fs::write(&path, json).map_err(|source| FixtureError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(path)
    }

    /// The block this fixture recorded.
    fn at(&self) -> BlockRef {
        BlockRef {
            number: BlockNumber::new(self.block),
            hash: BlockHash(self.hash.0),
            spec: SpecAt {
                executed_by: SpecVersion::new(self.spec.executed_by),
                state: SpecVersion::new(self.spec.state),
            },
        }
    }
}

fn state_path(dir: &Path, case: &str) -> PathBuf {
    dir.join("state").join(format!("{case}.json"))
}

fn metadata_path(dir: &Path, spec: SpecVersion) -> PathBuf {
    dir.join("metadata").join(format!("{spec}.scale"))
}

/// A request that recorded bytes cannot answer.
fn not_recorded(what: String) -> ChainError {
    ChainError::Unknown(Box::new(subxt::Error::other_str(what)))
}

fn create_parent(path: &Path) -> Result<(), FixtureError> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent).map_err(|source| FixtureError::Io {
        path: parent.to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_field_is_rejected() {
        let text = r#"{"block":1,"hash":"0x0000000000000000000000000000000000000000000000000000000000000000",
            "spec":{"executed_by":1,"state":1},"storage":[],"prefixes":[],"calls":[],"extra":0}"#;
        let err = serde_json::from_str::<Fixture>(text).unwrap_err();
        assert!(err.to_string().contains("unknown field `extra`"), "{err}");
    }

    #[test]
    fn a_hash_of_the_wrong_length_is_rejected() {
        let text = r#"{"block":1,"hash":"0x00","spec":{"executed_by":1,"state":1},
            "storage":[],"prefixes":[],"calls":[]}"#;
        assert!(serde_json::from_str::<Fixture>(text).is_err());
    }
}
