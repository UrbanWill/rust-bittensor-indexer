//! The limits every node call passes: the cap on calls a second, and with it the permits, the
//! timeout, and the retry policy that one process shares.

use crate::RetryPolicy;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{AcquireError, Semaphore, SemaphorePermit};
use tokio::time::{self, Instant};

/// The most tokens the bucket holds. With one, no two calls start closer than `1 / per_second`.
const BURST: f64 = 1.0;

/// The tokens in a bucket. A balance below zero is owed to the callers that wait for their turn.
struct Tokens {
    balance: f64,
    as_of: Instant,
}

/// Caps how many calls start per second.
///
/// The bucket gains `per_second` tokens a second and holds at most one. Each call takes one
/// token, so calls start at least `1 / per_second` apart.
pub struct TokenBucket {
    per_second: NonZeroU32,
    tokens: Mutex<Tokens>,
}

impl TokenBucket {
    /// A bucket that lets `per_second` calls start each second. It starts with its one token.
    pub fn new(per_second: NonZeroU32) -> TokenBucket {
        TokenBucket {
            per_second,
            tokens: Mutex::new(Tokens {
                balance: BURST,
                as_of: Instant::now(),
            }),
        }
    }

    /// Takes one token, and waits for it when the bucket holds none. Callers that wait get
    /// their tokens in the order they asked.
    pub async fn take(&self) {
        let wait = {
            let mut tokens = self.tokens.lock().unwrap_or_else(PoisonError::into_inner);
            reserve(&mut tokens, Instant::now(), self.per_second, BURST)
        };
        if !wait.is_zero() {
            time::sleep(wait).await;
        }
    }
}

/// Takes one token at `now` from a bucket that gains `per_second` tokens a second up to `burst`,
/// and returns how long the caller waits for it.
fn reserve(tokens: &mut Tokens, now: Instant, per_second: NonZeroU32, burst: f64) -> Duration {
    let rate = f64::from(per_second.get());
    let gained = now.duration_since(tokens.as_of).as_secs_f64() * rate;
    let balance = (tokens.balance + gained).min(burst) - 1.0;
    *tokens = Tokens {
        balance,
        as_of: now,
    };

    if balance >= 0.0 {
        Duration::ZERO
    } else {
        Duration::from_secs_f64(-balance / rate)
    }
}

/// What bounds the node calls of one process. Clones share the bucket and the permits, so one
/// value covers every job.
#[derive(Clone)]
pub struct RpcLimits {
    /// The cap on calls that start per second, `chain.rpc_max_per_second`.
    pub rate: Arc<TokenBucket>,
    /// One permit for each call in flight, `chain.rpc_max_in_flight`.
    pub permits: Arc<Semaphore>,
    /// The longest one call runs, `chain.rpc_timeout`. The wait for a permit and a token does
    /// not count.
    pub timeout: Duration,
    /// How a call that failed with a retryable error is made again.
    pub retry: RetryPolicy,
}

impl RpcLimits {
    pub(crate) async fn admit(
        &self,
        worker: &'static str,
    ) -> Result<SemaphorePermit<'_>, AcquireError> {
        let asked = Instant::now();
        let permit = self.permits.acquire().await?;
        self.rate.take().await;
        metrics::histogram!("bt_rpc_permit_wait_seconds", "worker" => worker)
            .record(asked.elapsed());

        Ok(permit)
    }
}

impl RpcLimits {
    /// Limits of `per_second` calls started each second, `in_flight` calls at once, `timeout`
    /// for one call, and `retry`.
    pub fn new(
        per_second: NonZeroU32,
        in_flight: NonZeroUsize,
        timeout: Duration,
        retry: RetryPolicy,
    ) -> RpcLimits {
        RpcLimits {
            rate: Arc::new(TokenBucket::new(per_second)),
            permits: Arc::new(Semaphore::new(in_flight.get())),
            timeout,
            retry,
        }
    }
}

/// The default of `chain.rpc_max_per_second`.
pub const DEFAULT_PER_SECOND: NonZeroU32 = NonZeroU32::new(120).unwrap();

/// The default of `chain.rpc_max_in_flight`.
pub const DEFAULT_IN_FLIGHT: NonZeroUsize = NonZeroUsize::new(16).unwrap();

/// The default of `chain.rpc_timeout`.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(90);

impl Default for RpcLimits {
    /// 120 calls a second, 16 calls in flight, 90 s for a call, and the default retry policy.
    fn default() -> Self {
        RpcLimits::new(
            DEFAULT_PER_SECOND,
            DEFAULT_IN_FLIGHT,
            DEFAULT_TIMEOUT,
            RetryPolicy::default(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use tokio::task::JoinSet;

    const CAP: NonZeroU32 = NonZeroU32::new(120).unwrap();
    const SECOND: Duration = Duration::from_secs(1);

    async fn busiest_second<F, Fut>(take: F) -> usize
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let take = Arc::new(take);
        let end = Instant::now() + 5 * SECOND;
        let mut callers = JoinSet::new();
        for _ in 0..64 {
            let take = Arc::clone(&take);
            callers.spawn(async move {
                let mut taken = Vec::new();
                while Instant::now() < end {
                    take().await;
                    taken.push(Instant::now());
                }
                taken
            });
        }
        let mut taken: Vec<Instant> = callers.join_all().await.into_iter().flatten().collect();
        taken.sort();

        (0..taken.len())
            .map(|first| {
                let second = taken[first] + SECOND;
                taken[first..].iter().take_while(|&&at| at < second).count()
            })
            .max()
            .unwrap_or(0)
    }

    #[tokio::test(start_paused = true)]
    async fn retry_one_token_bucket_keeps_every_window_at_the_cap() {
        let bucket = Arc::new(TokenBucket::new(CAP));
        let one_token = busiest_second(move || {
            let bucket = Arc::clone(&bucket);
            async move { bucket.take().await }
        })
        .await;

        let second_of_tokens = f64::from(CAP.get());
        let full = Mutex::new(Tokens {
            balance: second_of_tokens,
            as_of: Instant::now(),
        });
        let burst = busiest_second(move || {
            let mut tokens = full.lock().unwrap();
            time::sleep(reserve(&mut tokens, Instant::now(), CAP, second_of_tokens))
        })
        .await;

        assert_eq!(one_token, 120);
        assert!(
            burst > 120,
            "a bucket that holds a second of tokens and starts full kept every second at {burst}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retry_bucket_gives_tokens_in_the_order_callers_asked() {
        let bucket = TokenBucket::new(NonZeroU32::new(10).unwrap());
        let started = Instant::now();
        let waited = || async {
            bucket.take().await;
            started.elapsed()
        };

        let waits = tokio::join!(waited(), waited(), waited(), waited());

        let [first, second, third, fourth] = [0, 100, 200, 300].map(Duration::from_millis);
        assert_eq!(waits, (first, second, third, fourth));
    }
}
