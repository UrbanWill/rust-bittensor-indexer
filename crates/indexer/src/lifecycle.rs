use crate::COMMIT;
use crate::exit::{Exit, StopCut};
use bt_ingest::TaskFailed;
use bt_store::Store;
use std::process::ExitCode;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub(crate) fn log_start(command: &str, settings: &impl std::fmt::Debug) {
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        commit = COMMIT,
        command,
        settings = ?settings,
        "{command} starting"
    );
}

pub(crate) fn report_build() {
    metrics::gauge!(
        "bt_build_info",
        "version" => env!("CARGO_PKG_VERSION"),
        "commit" => COMMIT,
    )
    .set(1.0);
}

pub(crate) fn logged(command: &str, ended: anyhow::Result<()>) -> ExitCode {
    let Err(err) = ended else {
        return ExitCode::SUCCESS;
    };
    let exit = Exit::of(&err);
    if err.is::<TaskFailed>() {
        tracing::info!(command, "{command} stopped, because a task failed");
    } else if exit == Exit::StopCut {
        tracing::info!(command, error = %err, "{command} stopped before every task ended");
    } else {
        tracing::error!(
            command,
            error = format!("{err:#}"),
            "{command} stopped on an error"
        );
    }
    exit.into()
}

const POOL_REPORT_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) async fn report_pools(pools: Vec<(&'static str, Store)>, token: CancellationToken) {
    let mut ticks = tokio::time::interval(POOL_REPORT_INTERVAL);
    while token.run_until_cancelled(ticks.tick()).await.is_some() {
        for (pool, store) in &pools {
            store.report_connections(pool);
        }
    }
}

pub(crate) async fn until_signalled(
    token: CancellationToken,
    running: impl Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    let mut terminated = signal(SignalKind::terminate())?;
    let mut interrupted = signal(SignalKind::interrupt())?;
    let (signals, received) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = terminated.recv() => {}
                _ = interrupted.recv() => {}
            }
            if signals.send(()).is_err() {
                return;
            }
        }
    });

    until_stopped(token, running, received).await
}

async fn until_stopped(
    token: CancellationToken,
    running: impl Future<Output = anyhow::Result<()>>,
    mut signals: mpsc::UnboundedReceiver<()>,
) -> anyhow::Result<()> {
    tokio::pin!(running);
    tokio::select! {
        ended = &mut running => return ended,
        Some(()) = signals.recv() => {}
    }
    tracing::info!("stopping on a signal");
    token.cancel();
    tokio::select! {
        ended = &mut running => ended?,
        Some(()) = signals.recv() => {
            return Err(StopCut::SecondSignal.into());
        }
    }
    tracing::info!("stopped");

    Ok(())
}

pub(crate) async fn unless_cancelled<T>(
    token: &CancellationToken,
    step: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = token.cancelled() => None,
        done = step => Some(done),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::support;
    use std::future::pending;

    #[tokio::test]
    async fn a_second_signal_stops_a_run_that_hangs_at_once() {
        let token = CancellationToken::new();
        let (signals, received) = mpsc::unbounded_channel();
        let hangs = async { pending::<anyhow::Result<()>>().await };
        let stopping = tokio::spawn(until_stopped(token.clone(), hangs, received));

        signals.send(()).unwrap();
        token.cancelled().await;
        assert!(!stopping.is_finished());
        signals.send(()).unwrap();
        let err = support::within(stopping).await.unwrap().unwrap_err();

        assert_eq!(
            err.to_string(),
            "stopped at once on a second signal, before the tasks ended"
        );
        assert_eq!(Exit::of(&err).code(), 3);
    }

    #[test]
    fn a_failed_task_is_logged_once_at_error_and_any_other_failure_by_the_command() {
        let (events, _recording) = support::Events::record();
        let failed = bt_ingest::TaskFailed {
            task: bt_ingest::Task::Write { job: "prices" },
            error: bt_ingest::RunnerError::UpstreamClosed,
        };

        let codes = [
            logged("ingest", Err(failed.into())),
            logged("serve", Err(anyhow::anyhow!("cannot listen"))),
        ];

        assert_eq!(codes, [ExitCode::FAILURE, ExitCode::FAILURE]);
        assert_eq!(
            events.all(),
            [
                r#"message=ingest stopped, because a task failed command="ingest" "#,
                r#"message=serve stopped on an error command="serve" error="cannot listen" "#,
            ]
        );
    }

    #[tokio::test]
    async fn one_signal_waits_for_the_run_to_stop() {
        let token = CancellationToken::new();
        let (signals, received) = mpsc::unbounded_channel();
        let cancelled = token.clone();
        let stops = async move {
            cancelled.cancelled().await;
            anyhow::Ok(())
        };

        signals.send(()).unwrap();
        let ended = support::within(until_stopped(token, stops, received)).await;

        assert!(ended.is_ok(), "{ended:?}");
    }
}
