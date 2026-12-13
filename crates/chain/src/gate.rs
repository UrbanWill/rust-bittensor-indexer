//! The gate every node request passes.

use bt_domain::{Disposition, HasDisposition};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::time::{self, Instant};

use crate::{Call, ChainError, RpcLimits};

/// What every node request passes: a permit, a rate token, the timeout, and the metrics, under
/// the worker of the `Chain` that sends it. `Chain` hands its gate to each `BlockSource` method,
/// and a source sends each node request through it.
#[derive(Clone)]
pub struct Gate {
    pub(crate) limits: RpcLimits,
    worker: &'static str,
    sent: Arc<AtomicU64>,
}

impl Gate {
    /// A gate under `limits` that labels its requests with `worker`, and counts them from 0.
    pub fn new(limits: RpcLimits, worker: &'static str) -> Gate {
        Gate {
            limits,
            worker,
            sent: Arc::default(),
        }
    }

    /// The requests sent through this gate.
    pub(crate) fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// Sends `request`, the request `call` names, once it has a permit and a rate token, and
    /// fails it with `ChainError::Timeout` when it runs past the timeout.
    pub(crate) async fn send<T>(
        &self,
        call: Call,
        request: impl Future<Output = Result<T, ChainError>>,
    ) -> Result<T, ChainError> {
        let worker = self.worker;
        let _permit = self.limits.admit(worker).await.map_err(|_closed| {
            ChainError::unexpected(format!("{call}: the node call permits are closed"))
        })?;

        let _in_flight = InFlight::start(worker);
        self.sent.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let result = match time::timeout(self.limits.timeout, request).await {
            Ok(result) => result,
            Err(_elapsed) => Err(ChainError::Timeout {
                call,
                after: self.limits.timeout,
            }),
        };
        let method = call.method;
        metrics::histogram!("bt_rpc_request_seconds", "worker" => worker, "method" => method)
            .record(started.elapsed());
        metrics::counter!(
            "bt_rpc_requests_total",
            "worker" => worker,
            "method" => method,
            "outcome" => outcome(&result),
        )
        .increment(1);
        if let Err(ChainError::Disconnected { .. }) = &result {
            metrics::counter!("bt_rpc_disconnects_total").increment(1);
        }
        result
    }
}

struct InFlight(&'static str);

impl InFlight {
    fn start(worker: &'static str) -> InFlight {
        metrics::gauge!("bt_rpc_in_flight", "worker" => worker).increment(1);
        InFlight(worker)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        metrics::gauge!("bt_rpc_in_flight", "worker" => self.0).decrement(1);
    }
}

fn outcome<T>(result: &Result<T, ChainError>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(ChainError::Timeout { .. }) => "timeout",
        Err(err) if err.disposition() == Disposition::Retry => "retry",
        Err(_) => "error",
    }
}
