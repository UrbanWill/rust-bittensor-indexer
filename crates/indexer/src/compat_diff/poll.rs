//! A read of our database, repeated until a job has committed what the read looks for.

use std::time::Duration;

/// Runs `read` until it finds something, `every` apart, `rereads` more times at most after the
/// first. `None` when the last read found nothing either.
pub async fn until<T, E>(
    every: Duration,
    rereads: u32,
    mut read: impl AsyncFnMut() -> Result<Option<T>, E>,
) -> Result<Option<T>, E> {
    for left in (0..=rereads).rev() {
        if let Some(found) = read().await? {
            return Ok(Some(found));
        }
        if left > 0 {
            tokio::time::sleep(every).await;
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;
    use tokio::time::Instant;

    const EVERY: Duration = Duration::from_secs(12);

    /// A read that finds its own number, counted from 1, from the read numbered `from` on.
    fn found_from(from: u32) -> impl AsyncFnMut() -> Result<Option<u32>, Infallible> {
        let mut reads = 0;
        async move || {
            reads += 1;
            Ok((reads >= from).then_some(reads))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn until_returns_what_the_first_read_finds_without_a_wait() {
        let began = Instant::now();

        let found = until(EVERY, 3, found_from(1)).await;

        assert_eq!(found, Ok(Some(1)));
        assert_eq!(began.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn until_reads_again_until_a_read_finds_something() {
        let began = Instant::now();

        let found = until(EVERY, 3, found_from(3)).await;

        assert_eq!(found, Ok(Some(3)));
        assert_eq!(began.elapsed(), Duration::from_secs(24));
    }

    #[tokio::test(start_paused = true)]
    async fn until_gives_up_after_the_last_reread_without_another_wait() {
        let began = Instant::now();

        let found = until(EVERY, 3, found_from(5)).await;

        assert_eq!(found, Ok(None));
        assert_eq!(began.elapsed(), Duration::from_secs(36));
    }

    #[tokio::test(start_paused = true)]
    async fn until_returns_the_error_of_a_read() {
        let mut reads = 0;
        let read = async || {
            reads += 1;
            if reads == 2 {
                Err("lost")
            } else {
                Ok(None::<u32>)
            }
        };

        let found = until(EVERY, 3, read).await;

        assert_eq!(found, Err("lost"));
        assert_eq!(reads, 2);
    }
}
