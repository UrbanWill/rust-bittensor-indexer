use crate::exit::{Step, StopCut, WrongRole};
use crate::lifecycle::{
    log_start, logged, report_build, report_pools, unless_cancelled, until_signalled,
};
use crate::{COMMIT, config};
use anyhow::Context;
use bt_api::{AppState, Drained};
use bt_store::{RoleWrites, SchemaUse, Store};
use std::process::ExitCode;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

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
        let db = Store::connect(url, config.api.data_pool())
            .await
            .context(Step::ConnectDatabase)?;
        db.check_version(SchemaUse::Read)
            .await
            .context(Step::CheckSchema)?;
        refuse_a_writer(&db).await?;
        let ops_db = Store::connect(url, config.api.ops_pool()).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::start_ingest;
    use crate::testing::{ingest_config, recorded};
    use bt_test_support::ingest::{self as support, within};
    use std::time::Duration;

    #[allow(clippy::result_large_err)]
    fn serve_config(read_url: &str) -> config::Serve {
        let mut loaded = None;
        figment::Jail::expect_with(|jail| {
            jail.clear_env();
            jail.set_env("BT_DATABASE__READ_URL", read_url);
            loaded = Some(config::load_serve().map_err(|err| *err)?);
            Ok(())
        });
        loaded.unwrap()
    }

    async fn reader_url(url: &str) -> String {
        support::db::login_role("bt_test_reader").await;
        support::db::as_role(url, "bt_test_reader")
    }

    #[tokio::test]
    async fn serve_refuses_a_role_that_can_write() {
        let (_store, url) = support::db::migrated().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();

        let refused = run_serve(serve_config(&url), listener, CancellationToken::new()).await;

        assert_eq!(
            refused.unwrap_err().to_string(),
            "database.read_url connects as role `postgres`, which can write table \
             `_sqlx_migrations`. `serve` takes a role that only reads, such as the reader of \
             deploy/roles.sql"
        );
    }

    async fn sessions(store: &Store) -> Vec<String> {
        let mut tx = store.begin().await.unwrap();
        sqlx::query_scalar(
            "SELECT DISTINCT application_name FROM pg_stat_activity \
             WHERE datname = current_database() AND application_name LIKE 'bt-indexer %' \
             ORDER BY 1",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn ingest_and_serve_name_each_of_their_sessions() {
        let (ingest_observer, url) = support::db::migrated().await;
        let token = CancellationToken::new();
        let source = recorded();
        let config = ingest_config(&url, &[]);
        let (lock, supervisor) = start_ingest(&config, &token, async |_table| anyhow::Ok(source))
            .await
            .unwrap();
        let of_ingest = sessions(&ingest_observer).await;
        token.cancel();
        let _ = within(supervisor.run(Duration::from_secs(5))).await;
        drop(lock);

        let (serve_observer, url) = support::db::migrated().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token = CancellationToken::new();
        let serving = tokio::spawn(run_serve(
            serve_config(&reader_url(&url).await),
            listener,
            token.clone(),
        ));
        let of_serve = within(async {
            loop {
                let names = sessions(&serve_observer).await;
                if names.len() == 2 {
                    break names;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        token.cancel();
        within(serving).await.unwrap().unwrap();

        assert_eq!(of_ingest, ["bt-indexer ingest", "bt-indexer ingest lock"]);
        assert_eq!(of_serve, ["bt-indexer serve", "bt-indexer serve ops"]);
    }
}
