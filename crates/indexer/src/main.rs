//! The `bt-indexer` binary.

/// `COMMIT` as a literal, which the `concat!` of `cli::VERSION` needs and a constant cannot give.
macro_rules! commit {
    () => {
        env!("BT_GIT_COMMIT")
    };
}

mod checkpoint;
mod cli;
mod config;
mod dev;
mod exit;
mod ingest;
mod lifecycle;
mod node;
mod serve;
mod status;
mod text;

#[cfg(test)]
mod observability_test;
#[cfg(test)]
#[allow(clippy::result_large_err)]
mod testing;

use crate::exit::Exit;
use anyhow::Context;
use bt_store::{PoolSettings, SchemaUse, Store};
use clap::Parser;
use cli::{CheckpointCmd, Cli, Cmd, FixtureCmd, MetadataCmd};
use std::process::ExitCode;

const COMMIT: &str = commit!();

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse().cmd).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err:?}");
            Exit::of(&err).into()
        }
    }
}

async fn run(cmd: Cmd) -> anyhow::Result<ExitCode> {
    match cmd {
        Cmd::Chain { cmd } => dev::chain(cmd).await?,
        Cmd::Fixture {
            cmd: FixtureCmd::Record { block, case, read },
        } => {
            let node = config::load::<config::Node>()?;
            dev::fixture::record(&node.chain, block, &case, read).await?
        }
        Cmd::Metadata {
            cmd: MetadataCmd::Diff,
        } => dev::metadata::diff(&config::load::<config::Node>()).await?,
        Cmd::Checkpoint { cmd } => {
            let db = config::load::<config::Db>()?;
            let url = db.database.exposed_url();
            let done = match cmd {
                CheckpointCmd::Show => checkpoint::show(url).await?,
                CheckpointCmd::Reset { job, yes } => checkpoint::reset(url, &job, yes).await?,
                CheckpointCmd::Set { job, block, yes } => {
                    checkpoint::set(url, &job, block, yes).await?
                }
            };
            println!("{done}");
        }
        Cmd::Migrate => {
            let db = config::load::<config::Db>()?;
            let report = Store::migrate(db.database.exposed_url()).await?;
            if report.applied.is_empty() {
                println!("database is up to date");
            }
            for name in &report.applied {
                println!("applied {name}");
            }
        }
        Cmd::Ingest => return ingest::ingest(config::load()?).await,
        Cmd::Openapi => {
            let doc = bt_api::openapi_json().context("cannot serialize the OpenAPI document")?;
            print!("{doc}");
        }
        Cmd::Serve => return serve::serve(config::load_serve()?).await,
        Cmd::Status { watch } => {
            let db = config::load::<config::ReadDb>()?;
            status::run(db.database.exposed_read_url(), watch).await?
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// One connection named `application_name`, to a schema that `schema_use` can work with.
async fn connect_one(
    database_url: &str,
    application_name: &'static str,
    schema_use: SchemaUse,
) -> anyhow::Result<Store> {
    let settings = PoolSettings {
        max_connections: 1,
        application_name,
        ..PoolSettings::ingest()
    };
    let store = Store::connect(database_url, settings).await?;
    store.check_version(schema_use).await?;

    Ok(store)
}
