//! Retries an operation whose error says `Disposition::Retry`, with a wait that doubles.

use bt_domain::{Disposition, HasDisposition};
use rand::Rng;
use std::future::Future;
use std::num::NonZeroU32;
use std::time::Duration;
use tokio::time;
use tokio_util::sync::CancellationToken;

/// How often an operation is tried, and how long it waits between two tries.
#[derive(Clone, Debug)]
pub struct RetryPolicy {
    /// The longest wait after the first failed attempt. It doubles after each later one.
    pub first: Duration,
    /// The longest wait after any attempt.
    pub max: Duration,
    /// The attempts before the last error is returned, `chain.rpc_max_retries`.
    pub attempts: NonZeroU32,
}

impl Default for RetryPolicy {
    /// A first wait of 200 ms that doubles to 30 s, and the default of `chain.rpc_max_retries`.
    fn default() -> Self {
        RetryPolicy {
            first: Duration::from_millis(200),
            max: Duration::from_secs(30),
            attempts: const { NonZeroU32::new(8).unwrap() },
        }
    }
}

/// Runs `op` until it succeeds, fails with an error that is not `Disposition::Retry`, or has
/// failed `policy.attempts` times, and returns its last result. `op` builds a new future for
/// each attempt.
///
/// Between two attempts it waits a time that `policy` bounds. A cancel of `token` ends that wait
/// and returns the last error at once. An attempt that has begun always runs to its end, because
/// `token` is never checked during one.
pub async fn retry_with_backoff<T, E, F, Fut>(
    policy: &RetryPolicy,
    token: &CancellationToken,
    mut op: F,
) -> Result<T, E>
where
    E: HasDisposition,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let mut attempt = 1;
    loop {
        let err = match op().await {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };
        if err.disposition() != Disposition::Retry || attempt >= policy.attempts.get() {
            return Err(err);
        }

        // The generator is not `Send`. Held across the sleep, it would keep this future from
        // being spawned.
        let wait = backoff(policy, attempt, &mut rand::rng());
        tokio::select! {
            biased;
            () = token.cancelled() => return Err(err),
            () = time::sleep(wait) => {}
        }
        attempt += 1;
    }
}

/// The wait after failed attempt number `attempt`, counted from 1: a uniform time from zero to
/// `policy.first` doubled for each attempt after the first, at most `policy.max`. The full
/// jitter keeps callers that failed together from retrying together.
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
    use rand::SeedableRng;
    use rand::rngs::StdRng;
    use tokio::time::Instant;

    /// An error that holds the number of the attempt it ended and what the runner does after it.
    #[derive(Debug, PartialEq)]
    struct Failed(u32, Disposition);

    impl HasDisposition for Failed {
        fn disposition(&self) -> Disposition {
            self.1
        }
    }

    /// Runs an operation that fails every attempt with `disposition`, and returns how many
    /// attempts it got and what the retry returned.
    async fn always_failing(
        policy: &RetryPolicy,
        token: &CancellationToken,
        disposition: Disposition,
    ) -> (u32, Result<(), Failed>) {
        let mut attempts = 0;
        let result = retry_with_backoff(policy, token, || {
            attempts += 1;
            let attempt = attempts;
            async move { Err(Failed(attempt, disposition)) }
        })
        .await;

        (attempts, result)
    }

    #[tokio::test(start_paused = true)]
    async fn retry_stops_after_its_attempts() {
        let policy = RetryPolicy::default();
        let token = CancellationToken::new();

        let (attempts, result) = always_failing(&policy, &token, Disposition::Retry).await;

        assert_eq!(attempts, 8);
        assert_eq!(result, Err(Failed(8, Disposition::Retry)));
    }

    #[tokio::test(start_paused = true)]
    async fn retry_returns_the_first_success() {
        let policy = RetryPolicy::default();
        let token = CancellationToken::new();
        let mut attempts = 0;

        let result = retry_with_backoff(&policy, &token, || {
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

        assert_eq!(result, Ok(3));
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
            assert_eq!(result, Err(Failed(1, fatal)));
            assert_eq!(started.elapsed(), Duration::ZERO);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retry_cancel_during_the_wait_returns_the_last_error() {
        let hour = Duration::from_secs(3600);
        let policy = RetryPolicy {
            first: hour,
            max: hour,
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
        assert_eq!(result, Err(Failed(1, Disposition::Retry)));
        assert_eq!(started.elapsed(), cancelled_after);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_after_a_cancel_makes_one_attempt() {
        let policy = RetryPolicy::default();
        let token = CancellationToken::new();
        token.cancel();

        let (attempts, result) = always_failing(&policy, &token, Disposition::Retry).await;

        assert_eq!(attempts, 1);
        assert_eq!(result, Err(Failed(1, Disposition::Retry)));
    }

    #[test]
    fn retry_wait_doubles_from_first_to_max_with_full_jitter() {
        let policy = RetryPolicy::default();
        let mut rng = StdRng::seed_from_u64(29);
        let longest = [
            200, 400, 800, 1_600, 3_200, 6_400, 12_800, 25_600, 30_000, 30_000,
        ];

        for (attempt, longest) in (1..).zip(longest.map(Duration::from_millis)) {
            let waits: Vec<Duration> = (0..200)
                .map(|_| backoff(&policy, attempt, &mut rng))
                .collect();

            assert!(
                waits.iter().all(|wait| *wait <= longest),
                "attempt {attempt} waited past {longest:?}"
            );
            // Above half of the longest wait is above the longest wait of the attempt before.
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
