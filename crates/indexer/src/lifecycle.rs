//! The steps that `ingest` and `serve` share: the signals that stop them, the line that logs
//! their start, the build and pool metrics, and the line that logs their end.

use crate::COMMIT;
use crate::exit::{Exit, StopCut};
use bt_ingest::TaskFailed;
use bt_store::Store;
use std::process::ExitCode;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Logs the one line of a command's start, with the crate version and the settings. The
/// settings' `Debug` output shows no secret, because the node URL and the database URL are
/// `SecretString`s.
pub(crate) fn log_start(command: &str, settings: &impl std::fmt::Debug) {
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        commit = COMMIT,
        command,
        settings = ?settings,
        "{command} starting"
    );
}

/// Sets `bt_build_info` to 1, with the version and the commit as labels.
pub(crate) fn report_build() {
    metrics::gauge!(
        "bt_build_info",
        "version" => env!("CARGO_PKG_VERSION"),
        "commit" => COMMIT,
    )
    .set(1.0);
}

/// Logs the error that ended `command` at `error`, with its chain, and returns the exit code of
/// `Exit::of`. A task that failed was logged at `error` by the supervisor, with its task and
/// worker, and a stop cut off at its deadline was logged at `warn` where it was cut, so each of
/// those ends with one `info` line.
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

/// How often `bt_db_pool_connections` is read from the pools.
const POOL_REPORT_INTERVAL: Duration = Duration::from_secs(5);

/// Sets `bt_db_pool_connections` of each named pool now and then every `POOL_REPORT_INTERVAL`,
/// until `token` is cancelled.
pub(crate) async fn report_pools(pools: Vec<(&'static str, Store)>, token: CancellationToken) {
    let mut ticks = tokio::time::interval(POOL_REPORT_INTERVAL);
    while token.run_until_cancelled(ticks.tick()).await.is_some() {
        for (pool, store) in &pools {
            store.report_connections(pool);
        }
    }
}

/// Runs `running` to its end, or until SIGTERM or SIGINT, as `until_stopped` says.
///
/// The handlers are installed before `running` is first polled, so a signal during its start
/// stops it too.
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

/// Runs `running` to its end, or until the first of `signals`. On that signal it cancels
/// `token` and waits for `running`, which must stop on that cancel within its own deadline. A
/// second signal stops the wait at once and returns an error, so an operator can end a stop
/// that hangs.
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

/// Runs a step of a start, and returns `None` when `token` is cancelled first. The cancel wins
/// over a step that ends in the same poll, so an error that the cancel caused is not reported.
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

    /// A first signal cancels the token and waits for the run. A second ends the wait at once,
    /// with an error, while the run still hangs.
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

    /// The supervisor has logged a task's failure at `error`, so the end of `ingest` adds no
    /// second `error` line. Any other error is the one line that says why it stopped.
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

    /// After one signal, a run that stops on the cancel ends the wait with its own result.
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
