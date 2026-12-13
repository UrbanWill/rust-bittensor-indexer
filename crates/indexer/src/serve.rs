//! The `serve` command: its start, and its run until a signal or a failure.

use crate::exit::{Step, StopCut, WrongRole};
use crate::lifecycle::{
    log_start, logged, report_build, report_pools, unless_cancelled, until_signalled,
};
use crate::{COMMIT, config};
use anyhow::Context;
use bt_api::{AppState, Drained};
use bt_store::{PoolSettings, RoleWrites, SchemaUse, Store};
use std::process::ExitCode;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// Runs `serve` until a signal or a failure, and logs its error as `ingest` does.
pub(crate) async fn serve(config: config::Serve) -> anyhow::Result<ExitCode> {
    let listen_addr = config.api.listen_addr;
    let listener = TcpListener::bind(listen_addr)
        .await
        .context(Step::Listen(listen_addr))?;
    let _telemetry = bt_telemetry::init(&config.telemetry)?;
    log_start("serve", &config);
    let token = CancellationToken::new();
    let ended = until_signalled(token.clone(), run_serve(config, listener, token)).await;

    Ok(logged("serve", ended))
}

pub(crate) async fn run_serve(
    config: config::Serve,
    listener: TcpListener,
    token: CancellationToken,
) -> anyhow::Result<()> {
    report_build();
    let listen_addr = config.api.listen_addr;
    let connecting = async {
        let url = config.database.exposed_read_url();
        let db = Store::connect(url, config.api.pool(config.api.db_max_connections))
            .await
            .context(Step::ConnectDatabase)?;
        db.check_version(SchemaUse::Read)
            .await
            .context(Step::CheckSchema)?;
        refuse_a_writer(&db).await?;
        let ops = PoolSettings {
            application_name: "bt-indexer serve ops",
            ..config.api.pool(bt_api::OPS_DB_CONNECTIONS)
        };
        let ops_db = Store::connect(url, ops).await?;
        anyhow::Ok((db, ops_db))
    };
    let Some(stores) = unless_cancelled(&token, connecting).await else {
        return Ok(());
    };
    let (db, ops_db) = stores?;
    let pools = vec![("api", db.clone()), ("ops", ops_db.clone())];
    tokio::spawn(report_pools(pools, token.clone()));

    let api = config.api.clone();
    let state = AppState::new(db, ops_db, config.api).built_from(COMMIT);
    tokio::spawn(bt_api::refresh_gauges(state.clone(), token.clone()));
    tracing::info!(addr = %listen_addr, "serving the API");
    let deadline = config.shutdown_timeout;
    let app = bt_api::router(state);
    if let Drained::Dropped(_) = bt_api::serve(listener, app, &api, token, deadline).await {
        return Err(StopCut::Deadline.into());
    }

    Ok(())
}

/// Fails when the role of `db` may write a table, so that a bug in a handler cannot change
/// indexed data.
async fn refuse_a_writer(db: &Store) -> anyhow::Result<()> {
    if let RoleWrites {
        role,
        table: Some(table),
    } = db.writable_table().await?
    {
        return Err(WrongRole { role, table }.into());
    }

    Ok(())
}
