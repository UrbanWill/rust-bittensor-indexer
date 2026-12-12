//! The envelope of every data response: the rows, and the blocks they are from.

use bt_domain::{BlockNumber, Checkpoint, Schedule, Timestamp};
use chrono::DateTime;
use serde::Serialize;
use std::collections::BTreeMap;
use utoipa::openapi::schema::{ObjectBuilder, OneOfBuilder, Schema, Type};
use utoipa::openapi::{Ref, RefOr};
use utoipa::{PartialSchema, ToSchema};

/// The body of a route that lists rows.
#[derive(Debug, Serialize, ToSchema)]
pub struct List<T> {
    /// The rows.
    pub data: Vec<T>,
    /// The blocks the rows are from.
    pub as_of: AsOf,
    /// The `cursor` of the next page. `null` when no row follows the last one of `data`.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// The body of a route that returns one item.
#[derive(Debug, Serialize, ToSchema)]
pub struct Item<T> {
    /// The item.
    pub data: T,
    /// The blocks the item is from.
    pub as_of: AsOf,
}

impl<T> List<T> {
    /// A list that holds every row there is.
    pub(crate) fn whole(data: Vec<T>, as_of: AsOf) -> List<T> {
        List {
            data,
            as_of,
            next_cursor: None,
        }
    }

    /// One page of a list, with the cursor of the next one.
    pub(crate) fn page(data: Vec<T>, next_cursor: Option<String>, as_of: AsOf) -> List<T> {
        List {
            data,
            as_of,
            next_cursor,
        }
    }
}

/// The blocks a response was computed from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[schema(examples(json!({
    "block": 9491000, "time": "2026-11-12T15:01:12Z",
    "sources": {"validators": {"block": 9491300, "time": "2026-11-12T16:01:12Z"},
        "baskets": {"block": 9491000, "time": "2026-11-12T15:01:12Z"}, "epochs": null}
})))]
pub struct AsOf {
    /// The lowest `block` among `sources`. Every value in the response is from this block or a
    /// later one. `null` when no source has committed a block.
    #[schema(value_type = Option<u32>, required = true)]
    pub block: Option<BlockNumber>,
    /// The chain time of `block`. `null` where `block` is, and while the time of that block is
    /// not stored.
    #[schema(value_type = Option<String>, format = DateTime, required = true)]
    pub time: Option<Timestamp>,
    /// Where each job stood whose rows the response reads.
    pub sources: Sources,
}

/// The jobs whose rows a response reads, each by its name, such as `validators`. A job that has
/// committed no block is `null`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Sources(BTreeMap<&'static str, Option<Source>>);

impl PartialSchema for Sources {
    /// An object with a job's name as each key, which a derive cannot say for a map whose
    /// values can be `null`.
    fn schema() -> RefOr<Schema> {
        let source = OneOfBuilder::new()
            .item(ObjectBuilder::new().schema_type(Type::Null))
            .item(Ref::from_schema_name(Source::name()))
            .build();

        ObjectBuilder::new()
            .description(Some(
                "Each job whose rows the response reads, by its name. `null` for a job that has \
                 committed no block",
            ))
            .additional_properties(Some(Schema::OneOf(source)))
            .into()
    }
}

impl ToSchema for Sources {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        schemas.push((Source::name().into_owned(), Source::schema()));
    }
}

/// Where one job stood when the response was computed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Source {
    /// The last block the job committed. Its rows in the response are from this block.
    #[schema(value_type = u32)]
    pub block: BlockNumber,
    /// The chain time of `block`. `null` while it is not stored, which is from
    /// `bt-indexer checkpoint set` until the job's next commit.
    #[schema(value_type = Option<String>, format = DateTime, required = true)]
    pub time: Option<Timestamp>,
}

impl AsOf {
    /// The `as_of` of an answer that reads the rows of `feeds`, as `checkpoints` stand.
    pub(crate) fn of(feeds: &[(&'static str, Schedule)], checkpoints: &[Checkpoint]) -> AsOf {
        let sources: BTreeMap<&'static str, Option<Source>> = feeds
            .iter()
            .map(|(worker, _)| {
                let row = checkpoints.iter().find(|cp| cp.worker == *worker);
                (*worker, row.and_then(Source::of))
            })
            .collect();
        let oldest = sources.values().flatten().min_by_key(|source| source.block);

        AsOf {
            block: oldest.map(|source| source.block),
            time: oldest.and_then(|source| source.time),
            sources: Sources(sources),
        }
    }
}

impl Source {
    /// Where the job of `checkpoint` stands. `None` before its first commit.
    fn of(checkpoint: &Checkpoint) -> Option<Source> {
        let committed = checkpoint.last_block >= checkpoint.start_block;
        let stored = checkpoint.last_block_ts.0 != DateTime::UNIX_EPOCH;

        committed.then(|| Source {
            block: checkpoint.last_block,
            time: stored.then_some(checkpoint.last_block_ts),
        })
    }
}
