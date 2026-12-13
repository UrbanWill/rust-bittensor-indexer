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
mod fixture;
mod ingest;
mod lifecycle;
mod metadata;
mod node;
mod serve;
mod specs;
mod status;
mod validators;

#[cfg(test)]
mod start_test;
#[cfg(test)]
use bt_test_support::ingest as support;

use crate::exit::Exit;
use anyhow::Context;
use bt_store::Store;
use clap::Parser;
use cli::{CheckpointCmd, Cli, Cmd};
use std::process::ExitCode;

/// The commit the binary is built from, or `unknown` when it was built outside a git checkout.
const COMMIT: &str = commit!();

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse().cmd).await {
        Ok(code) => code,
        // `ingest` and `serve` log their own errors once the logs have started. What reaches
        // here came before, such as a config error, or from a command that writes no log.
        Err(err) => {
            eprintln!("Error: {err:?}");
            Exit::of(&err).into()
        }
    }
}

async fn run(cmd: Cmd) -> anyhow::Result<ExitCode> {
    match cmd {
        Cmd::Chain { cmd } => dev::chain(cmd).await?,
        Cmd::Fixture { cmd } => dev::fixture(cmd).await?,
        Cmd::Metadata { cmd } => dev::metadata(cmd).await?,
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
