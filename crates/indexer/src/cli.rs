//! The commands and arguments of `bt-indexer`, and its help.

use crate::exit::Exit;
use crate::fixture;
use bt_domain::{BlockNumber, JobName};
use clap::builder::PossibleValuesParser;
use clap::{Parser, Subcommand};

/// The version that `--version` prints: the crate version and the commit of the build.
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (commit ", commit!(), ")");

/// Where the settings come from, for the help of each command that reads them.
macro_rules! settings_help {
    () => {
        "Settings come from four layers, each over the one before: the defaults built in, \
         config/default.toml, the file that BT_CONFIG names, and BT_ variables, where __ \
         separates the levels, as in BT_DATABASE__URL for database.url. The node and database \
         URLs come only from BT_CHAIN__URLS, BT_DATABASE__URL and BT_DATABASE__READ_URL."
    };
}

pub(crate) const SETTINGS: &str = settings_help!();

/// The text after `bt-indexer --help`: the settings and the exit codes.
fn help() -> String {
    let codes: Vec<String> = Exit::CODES
        .iter()
        .map(|(code, meaning)| format!("{code:>4}  {meaning}"))
        .collect();

    format!("{SETTINGS}\n\nExit codes:\n{}", codes.join("\n"))
}

/// Indexes the Bittensor chain into PostgreSQL and serves it over HTTP.
///
/// Run `migrate`, then `ingest` and `serve`. `chain`, `fixture` and `metadata` are for
/// development.
#[derive(Parser)]
#[command(name = "bt-indexer", version = VERSION, after_help = help())]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) cmd: Cmd,
}

#[derive(Subcommand)]
pub(crate) enum Cmd {
    /// Apply the database migrations.
    #[command(after_help = SETTINGS)]
    Migrate,
    /// Follow the finalized head and run every job until interrupted.
    #[command(after_help = SETTINGS)]
    Ingest,
    /// Serve the HTTP API until interrupted.
    #[command(after_help = SETTINGS)]
    Serve,
    /// Show where each job is, from the database alone.
    #[command(after_help = SETTINGS)]
    Status {
        /// Print the table again every 2 seconds until Ctrl-C.
        #[arg(long)]
        watch: bool,
    },
    /// Show a job's stored checkpoint, or change where a job goes on from.
    Checkpoint {
        #[command(subcommand)]
        cmd: CheckpointCmd,
    },
    /// Print the OpenAPI document of the HTTP API.
    Openapi,
    /// For development: inspect the chain.
    Chain {
        #[command(subcommand)]
        cmd: ChainCmd,
    },
    /// For development: record test fixtures.
    Fixture {
        #[command(subcommand)]
        cmd: FixtureCmd,
    },
    /// For development: compare runtime metadata between specs.
    Metadata {
        #[command(subcommand)]
        cmd: MetadataCmd,
    },
}

#[derive(Subcommand)]
pub(crate) enum CheckpointCmd {
    /// Print every job's checkpoint row, with the start setting it was created with.
    Show,
    /// Delete a job's checkpoint, so that the next `ingest` starts the job again from
    /// `jobs.<job>.start`. The rows the job stored stay. It refuses while `ingest` runs.
    Reset {
        /// The job.
        #[arg(value_parser = job_names())]
        job: String,
        /// Delete the checkpoint. Without it, the command prints what it would do.
        #[arg(long)]
        yes: bool,
    },
    /// Move a job's checkpoint back to a block inside its history, so that the next `ingest`
    /// reads the job again from the block after it. It refuses while `ingest` runs.
    Set {
        /// The job.
        #[arg(value_parser = job_names())]
        job: String,
        /// The block the job has read up to. It is below the job's last block.
        block: BlockNumber,
        /// Move the checkpoint. Without it, the command prints what it would do.
        #[arg(long)]
        yes: bool,
    },
}

/// The names a `<job>` argument takes.
fn job_names() -> PossibleValuesParser {
    PossibleValuesParser::new(JobName::ALL.map(JobName::as_str))
}

#[derive(Subcommand)]
pub(crate) enum ChainCmd {
    /// Print the spec that executed a block and the spec of its state.
    Spec {
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
    },
    /// Print the runtime API metadata's spec and whether it declares two items.
    Metadata {
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
    },
    /// Print a block's specs and its timestamp, with the spec whose metadata decoded it.
    Read {
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
        /// The bound on each node call, in milliseconds. Omit it to use the default.
        #[arg(long)]
        rpc_timeout_ms: Option<u64>,
    },
    /// Print every subnet's price and reserves at a block.
    Prices {
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
    },
    /// Print `spec,first_block` for the spec at a block and every runtime upgrade after it.
    Specs {
        /// The block to start from. It gives the first row.
        #[arg(long)]
        from: BlockNumber,
    },
    /// Read every input of the validator snapshot at a block, and print its delegates, key pages,
    /// node requests, and seconds.
    Validators {
        /// The block number.
        #[arg(long)]
        block: BlockNumber,
        /// Print `hotkey weighted_stake` for the 20 largest validators instead, recomputed
        /// from the block's storage. The counts go to stderr.
        #[arg(long)]
        stake: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum MetadataCmd {
    /// Print, as Markdown, each spec in `fixtures/specs.csv` where an item we read or decode
    /// changed type. Caches each spec's metadata in `.cache/metadata`.
    Diff,
}

#[derive(Subcommand)]
pub(crate) enum FixtureCmd {
    /// Run one `Chain` read at a block and save the bytes it fetched as `fixtures/state/<case>.json`.
    Record {
        /// The block number.
        #[arg(long)]
        block: BlockNumber,
        /// The test case, which names the file.
        #[arg(long)]
        case: String,
        /// The read to run.
        #[arg(long, value_enum)]
        read: fixture::Read,
    },
}
