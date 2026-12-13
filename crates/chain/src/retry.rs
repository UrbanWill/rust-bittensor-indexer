//! Retries an operation whose error says `Disposition::Retry`, with a wait that doubles, until
//! the operation has gone a set time without a success.

use bt_domain::{BlockNumber, Disposition, HasDisposition};
use rand::Rng;
use std::fmt::Display;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;

/// The default of `chain.rpc_retry_for`.
pub const DEFAULT_RETRY_FOR: Duration = Duration::from_secs(10 * 60);

/// How long an operation waits between two tries, and how long it is tried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// The longest wait after the first failed attempt. It doubles after each later one.
    pub first: Duration,
    /// The longest wait after any attempt.
    pub max: Duration,
    /// How long the operation may go without a success, from the start of its first attempt,
    /// before its last error is returned: `chain.rpc_retry_for` for a node call, and
    /// `ingest.commit_retry_for` for a commit.
    pub give_up_after: Duration,
}

impl Default for RetryPolicy {
    /// A first wait of 200 ms that doubles to 60 s, and the default of `chain.rpc_retry_for`.
    fn default() -> Self {
        RetryPolicy {
            first: Duration::from_millis(200),
            max: Duration::from_secs(60),
            give_up_after: DEFAULT_RETRY_FOR,
        }
    }
}

/// The operations of one worker that wait between two attempts. `bt_job_retrying{worker}` is 1
/// while there is at least one, and 0 once there is none. Clones share the count, so a job's
/// reads and its commits show in one gauge.
#[derive(Clone)]
pub struct Retrying {
    worker: &'static str,
    waiting: Arc<Mutex<usize>>,
}

impl Retrying {
    /// Counts for `worker`. The worker's gauge appears with its first wait.
    pub fn new(worker: &'static str) -> Retrying {
        Retrying {
            worker,
            waiting: Arc::default(),
        }
    }

    /// Sets the worker's gauge to 0 now, so that it exists before the worker's first wait.
    pub fn exported(self) -> Retrying {
        self.gauge().set(0.0);
        self
    }

    fn gauge(&self) -> metrics::Gauge {
        metrics::gauge!("bt_job_retrying", "worker" => self.worker)
    }

    fn wait(&self) -> Waiting<'_> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        *waiting += 1;
        // The gauge is set under the lock, so that two waits that begin and end at the same
        // time leave it at the value of the one that took the lock last.
        self.gauge().set(1.0);

        Waiting(self)
    }
}

struct Waiting<'a>(&'a Retrying);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let retrying = self.0;
        let mut waiting = retrying
            .waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *waiting = waiting.saturating_sub(1);
        if *waiting == 0 {
            retrying.gauge().set(0.0);
        }
    }
}

/// One retried operation, as the warning of each of its waits names it.
pub struct Retried<'a> {
    /// The worker that runs the operation, and its count of waits.
    pub retrying: &'a Retrying,
    /// The operation: the chain call, such as `block_ref` or `state_call`, or `commit` for a
    /// writer's transaction.
    pub operation: &'static str,
    /// The block the operation is for, or `None` for a read of the finalized head.
    pub block: Option<BlockNumber>,
}

/// How `retry_with_backoff` ended.
#[derive(Debug, PartialEq, Eq)]
pub enum RetryOutcome<T, E> {
    /// An attempt succeeded.
    Done(T),
    /// The last attempt failed with an error that is not `Disposition::Retry`, or after the time
    /// ran out.
    Failed(E),
    /// The token was cancelled after a failed attempt whose error is `Disposition::Retry`. Holds
    /// that error.
    Cancelled(E),
}

/// Runs `op` until it succeeds, fails with an error that is not `Disposition::Retry`, or has
/// gone `policy.give_up_after` without a success, and returns how it ended. `op` builds a new
/// future for each attempt.
///
/// The time counts from the start of the first attempt. An attempt that began before it ran out
/// runs to its end, and the last wait is cut so that the last attempt begins when it runs out.
///
/// Between two attempts it waits a time that `policy` bounds. `bt_job_retrying` of the worker
/// of `retried` is 1 during the wait. Each wait after the first logs one warning with the worker,
/// the operation, the block, the number of the attempt that failed, and its error. The first wait
/// logs nothing, because a call that the node limited succeeds on its second attempt.
///
/// A cancel of `token` ends the wait at once with `RetryOutcome::Cancelled`. A retryable failure
/// that ends the time after a cancel is `Cancelled` too. An attempt that has begun always runs to
/// its end, because `token` is never checked during one.
pub async fn retry_with_backoff<T, E, F, Fut>(
    policy: &RetryPolicy,
    token: &CancellationToken,
    retried: &Retried<'_>,
    mut op: F,
) -> RetryOutcome<T, E>
where
    E: HasDisposition + Display,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let give_up_at = Instant::now() + policy.give_up_after;
    let mut attempt: u32 = 1;
    loop {
        let err = match op().await {
            Ok(value) => return RetryOutcome::Done(value),
            Err(err) => err,
        };
        let now = Instant::now();
        if err.disposition() != Disposition::Retry {
            return RetryOutcome::Failed(err);
        }
        if now >= give_up_at {
            return if token.is_cancelled() {
                RetryOutcome::Cancelled(err)
            } else {
                RetryOutcome::Failed(err)
            };
        }

        // The generator is not `Send`. Held across the sleep, it would keep this future from
        // being spawned.
        let wait = backoff(policy, attempt, &mut rand::rng()).min(give_up_at - now);
        if attempt > 1 {
            tracing::warn!(
                worker = retried.retrying.worker,
                operation = retried.operation,
                block = retried.block.map(BlockNumber::get),
                attempt,
                error = %err,
                "the attempt failed, and the next one follows a wait"
            );
        }
        let _waiting = retried.retrying.wait();
        tokio::select! {
            biased;
            () = token.cancelled() => return RetryOutcome::Cancelled(err),
            () = time::sleep(wait) => {}
        }
        attempt = attempt.saturating_add(1);
    }
}

fn backoff(policy: &RetryPolicy, attempt: u32, rng: &mut impl Rng) -> Duration {
    let doublings = attempt.saturating_sub(1);
    let longest = policy
        .first
        .saturating_mul(2_u32.saturating_pow(doublings))
        .min(policy.max);

    longest.mul_f64(rng.random())
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
    use rand::SeedableRng;
    use rand::rngs::StdRng;
    use std::fmt;
    use std::sync::atomic::{AtomicBool, Ordering};

    const SECOND: Duration = Duration::from_secs(1);
    const HOUR: Duration = Duration::from_secs(3600);

    #[derive(Debug, PartialEq)]
    struct Failed(u32, Disposition);

    impl HasDisposition for Failed {
        fn disposition(&self) -> Disposition {
            self.1
        }
    }

    impl fmt::Display for Failed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "attempt {} failed", self.0)
        }
    }

    fn retried(retrying: &Retrying) -> Retried<'_> {
        Retried {
            retrying,
            operation: "test_call",
            block: Some(BlockNumber::new(7)),
        }
    }

    /// Fails every attempt after `attempt_takes`, and returns how many attempts were made.
    async fn always_failing_after(
        attempt_takes: Duration,
        policy: &RetryPolicy,
        token: &CancellationToken,
        disposition: Disposition,
    ) -> (u32, RetryOutcome<(), Failed>) {
        let retrying = Retrying::new("test");
        let mut attempts = 0;
        let result = retry_with_backoff(policy, token, &retried(&retrying), || {
            attempts += 1;
            let attempt = attempts;
            async move {
                time::sleep(attempt_takes).await;
                Err(Failed(attempt, disposition))
            }
        })
        .await;

        (attempts, result)
    }

    async fn always_failing(
        policy: &RetryPolicy,
        token: &CancellationToken,
        disposition: Disposition,
    ) -> (u32, RetryOutcome<(), Failed>) {
        always_failing_after(Duration::ZERO, policy, token, disposition).await
    }

    #[tokio::test(start_paused = true)]
    async fn retry_goes_on_past_eight_attempts_and_stops_when_its_time_runs_out() {
        let policy = RetryPolicy::default();
        let token = CancellationToken::new();
        let started = Instant::now();

        let (attempts, result) = always_failing(&policy, &token, Disposition::Retry).await;

        assert!(attempts > 8, "{attempts} attempts");
        assert_eq!(started.elapsed(), Duration::from_secs(600));
        assert_eq!(
            result,
            RetryOutcome::Failed(Failed(attempts, Disposition::Retry))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retry_lets_the_attempt_that_began_before_its_time_ran_out_end() {
        let no_wait = RetryPolicy {
            first: Duration::ZERO,
            max: Duration::ZERO,
            give_up_after: Duration::from_secs(600),
        };
        let token = CancellationToken::new();
        let started = Instant::now();

        let call_times_out = Duration::from_secs(90);
        let (attempts, result) =
            always_failing_after(call_times_out, &no_wait, &token, Disposition::Retry).await;

        assert_eq!(attempts, 7);
        assert_eq!(started.elapsed(), Duration::from_secs(630));
        assert_eq!(result, RetryOutcome::Failed(Failed(7, Disposition::Retry)));
    }

    #[tokio::test(start_paused = true)]
    async fn retry_returns_the_first_success() {
        let policy = RetryPolicy::default();
        let token = CancellationToken::new();
        let retrying = Retrying::new("test");
        let mut attempts = 0;

        let result = retry_with_backoff(&policy, &token, &retried(&retrying), || {
            attempts += 1;
            let attempt = attempts;
            async move {
                if attempt < 3 {
                    return Err(Failed(attempt, Disposition::Retry));
                }
                Ok(attempt)
            }
        })
        .await;

        assert_eq!(result, RetryOutcome::Done(3));
        assert_eq!(attempts, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_leaves_an_error_that_is_not_retry_alone() {
        let policy = RetryPolicy::default();
        let token = CancellationToken::new();

        for fatal in [Disposition::StopJob, Disposition::StopProcess] {
            let started = Instant::now();
            let (attempts, result) = always_failing(&policy, &token, fatal).await;

            assert_eq!(attempts, 1);
            assert_eq!(result, RetryOutcome::Failed(Failed(1, fatal)));
            assert_eq!(started.elapsed(), Duration::ZERO);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retry_cancel_during_the_wait_returns_the_last_error() {
        let policy = RetryPolicy {
            first: HOUR,
            max: HOUR,
            ..RetryPolicy::default()
        };
        let token = CancellationToken::new();
        let cancelled_after = Duration::from_millis(1);
        let cancel = token.clone();
        tokio::spawn(async move {
            time::sleep(cancelled_after).await;
            cancel.cancel();
        });
        let started = Instant::now();

        let (attempts, result) = always_failing(&policy, &token, Disposition::Retry).await;

        assert_eq!(attempts, 1);
        assert_eq!(
            result,
            RetryOutcome::Cancelled(Failed(1, Disposition::Retry))
        );
        assert_eq!(started.elapsed(), cancelled_after);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_after_a_cancel_makes_one_attempt() {
        let policy = RetryPolicy::default();
        let token = CancellationToken::new();
        token.cancel();

        let (attempts, result) = always_failing(&policy, &token, Disposition::Retry).await;

        assert_eq!(attempts, 1);
        assert_eq!(
            result,
            RetryOutcome::Cancelled(Failed(1, Disposition::Retry))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retry_whose_time_runs_out_after_a_cancel_is_cancelled() {
        let no_time = RetryPolicy {
            give_up_after: Duration::ZERO,
            ..RetryPolicy::default()
        };
        let token = CancellationToken::new();
        token.cancel();

        let (attempts, result) = always_failing(&no_time, &token, Disposition::Retry).await;

        assert_eq!(attempts, 1);
        assert_eq!(
            result,
            RetryOutcome::Cancelled(Failed(1, Disposition::Retry))
        );
    }

    fn retrying_gauge(snapshotter: &Snapshotter, worker: &str) -> Option<f64> {
        snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .find_map(|(key, _, _, value)| {
                let key = key.key();
                let of_worker = key.labels().any(|l| l.value() == worker);
                match value {
                    DebugValue::Gauge(value) if key.name() == "bt_job_retrying" && of_worker => {
                        Some(value.into_inner())
                    }
                    _ => None,
                }
            })
    }

    #[tokio::test(start_paused = true)]
    async fn retrying_gauge_is_1_while_any_operation_of_the_worker_waits() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _local = metrics::set_default_local_recorder(&recorder);
        let retrying = Retrying::new("prices").exported();
        let token = CancellationToken::new();
        let failing_until = |succeeds: &Arc<AtomicBool>| {
            let (retrying, token, succeeds) = (retrying.clone(), token.clone(), succeeds.clone());
            tokio::spawn(async move {
                let policy = RetryPolicy {
                    first: SECOND,
                    max: SECOND,
                    give_up_after: HOUR,
                };
                retry_with_backoff(&policy, &token, &retried(&retrying), || {
                    let succeeds = succeeds.load(Ordering::Relaxed);
                    async move { succeeds.then_some(()).ok_or(Failed(0, Disposition::Retry)) }
                })
                .await
            })
        };
        let (first_succeeds, second_succeeds) = (Arc::default(), Arc::default());

        let before = retrying_gauge(&snapshotter, "prices");
        let first = failing_until(&first_succeeds);
        let second = failing_until(&second_succeeds);
        time::sleep(10 * SECOND).await;
        let both_wait = retrying_gauge(&snapshotter, "prices");
        first_succeeds.store(true, Ordering::Relaxed);
        assert_eq!(first.await.unwrap(), RetryOutcome::Done(()));
        // A snapshot resets the gauge it reads. The second operation sets it again when its
        // next wait begins, which is at most one `max` away.
        time::sleep(2 * SECOND).await;
        let one_waits = retrying_gauge(&snapshotter, "prices");
        second_succeeds.store(true, Ordering::Relaxed);
        assert_eq!(second.await.unwrap(), RetryOutcome::Done(()));
        let none_waits = retrying_gauge(&snapshotter, "prices");

        assert_eq!(
            (before, both_wait, one_waits, none_waits),
            (Some(0.0), Some(1.0), Some(1.0), Some(0.0))
        );
    }

    #[test]
    fn retry_wait_doubles_from_first_to_max_with_full_jitter() {
        let policy = RetryPolicy::default();
        let mut rng = StdRng::seed_from_u64(29);
        let longest = [
            200, 400, 800, 1_600, 3_200, 6_400, 12_800, 25_600, 51_200, 60_000, 60_000,
        ];

        for (attempt, longest) in (1..).zip(longest.map(Duration::from_millis)) {
            let waits: Vec<Duration> = (0..200)
                .map(|_| backoff(&policy, attempt, &mut rng))
                .collect();

            assert!(
                waits.iter().all(|wait| *wait <= longest),
                "attempt {attempt} waited past {longest:?}"
            );
            assert!(
                waits.iter().any(|wait| *wait > longest / 2),
                "attempt {attempt} never waited near {longest:?}"
            );
            assert!(
                waits.iter().any(|wait| *wait < longest / 2),
                "attempt {attempt} has no jitter"
            );
        }
    }

    #[test]
    fn retry_wait_stays_at_max_for_any_attempt() {
        let policy = RetryPolicy::default();
        let mut rng = StdRng::seed_from_u64(29);

        for attempt in [0, 33, 64, u32::MAX] {
            assert!(backoff(&policy, attempt, &mut rng) <= policy.max);
        }
    }
}
