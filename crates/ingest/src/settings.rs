//! The settings a job runs with: how many blocks it reads at once, when its writer commits,
//! the channel between its stages, and how a failed commit is made again.

use bt_chain::RetryPolicy;
use bt_domain::Mode;
use std::num::NonZeroUsize;
use std::time::Duration;

/// The default number of blocks in the channel from a job's reads to its writer,
/// `ingest.channel_capacity`.
pub const DEFAULT_CHANNEL_CAPACITY: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// What a job reads and commits with in one mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeSettings {
    /// The blocks the job reads at once.
    pub concurrency: NonZeroUsize,
    /// When the job's writer commits.
    pub batch: BatchSettings,
}

impl ModeSettings {
    /// The defaults of `ingest.backfill.*`.
    pub const BACKFILL: ModeSettings = ModeSettings {
        concurrency: NonZeroUsize::new(8).unwrap(),
        batch: BatchSettings::BACKFILL,
    };

    /// The defaults of `ingest.live.*`.
    pub const LIVE: ModeSettings = ModeSettings {
        concurrency: NonZeroUsize::new(4).unwrap(),
        batch: BatchSettings::LIVE,
    };
}

/// A job's settings in each mode. `mode` says which mode a job is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobModes {
    /// The settings of a job that is behind, `ingest.backfill.*`.
    pub backfill: ModeSettings,
    /// The settings of a job that follows the head, `ingest.live.*`.
    pub live: ModeSettings,
}

impl JobModes {
    /// The settings of `mode`.
    pub fn settings(&self, mode: Mode) -> ModeSettings {
        match mode {
            Mode::Backfill => self.backfill,
            Mode::Live => self.live,
        }
    }

    /// These settings with at most `reads` blocks read at once in either mode.
    pub fn capped(mut self, reads: NonZeroUsize) -> JobModes {
        self.backfill.concurrency = self.backfill.concurrency.min(reads);
        self.live.concurrency = self.live.concurrency.min(reads);
        self
    }
}

impl Default for JobModes {
    fn default() -> Self {
        JobModes {
            backfill: ModeSettings::BACKFILL,
            live: ModeSettings::LIVE,
        }
    }
}

/// When the writer commits: once a batch holds `blocks` blocks, or `max_wait` after its first
/// block arrived, whichever comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchSettings {
    /// The most blocks one transaction commits.
    pub blocks: NonZeroUsize,
    /// The longest a block waits in the batch before it commits.
    pub max_wait: Duration,
}

impl BatchSettings {
    /// The defaults of `ingest.backfill.batch_blocks` and `ingest.backfill.batch_max_wait`.
    pub const BACKFILL: BatchSettings = BatchSettings {
        blocks: NonZeroUsize::new(500).unwrap(),
        max_wait: Duration::from_secs(5),
    };

    /// The default of `ingest.live.batch_blocks`, with the live wait of 0, which is a constant
    /// and not a key. Each block commits as soon as it arrives.
    pub const LIVE: BatchSettings = BatchSettings {
        blocks: NonZeroUsize::MIN,
        max_wait: Duration::ZERO,
    };
}

/// The default of `ingest.commit_retry_for`.
pub const DEFAULT_COMMIT_RETRY_FOR: Duration = Duration::from_secs(2 * 60);

/// The waits of a node call, with `give_up_after` as the time a commit may go without a success.
pub fn commit_policy(give_up_after: Duration) -> RetryPolicy {
    RetryPolicy {
        give_up_after,
        ..RetryPolicy::default()
    }
}

/// Everything a job runs with besides its job, its dependencies and its plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobSettings {
    /// The settings of each mode.
    pub modes: JobModes,
    /// The blocks in the channel from the job's reads to its writer.
    pub channel_capacity: NonZeroUsize,
    /// The waits between two attempts of a failed commit.
    pub commit_retry: RetryPolicy,
}

impl Default for JobSettings {
    fn default() -> Self {
        JobSettings {
            modes: JobModes::default(),
            channel_capacity: DEFAULT_CHANNEL_CAPACITY,
            commit_retry: commit_policy(DEFAULT_COMMIT_RETRY_FOR),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reads(modes: JobModes) -> (usize, usize) {
        (
            modes.backfill.concurrency.get(),
            modes.live.concurrency.get(),
        )
    }

    #[test]
    fn a_cap_lowers_the_reads_at_once_of_each_mode_above_it() {
        let modes = JobModes::default();
        let cap = |n| modes.capped(NonZeroUsize::new(n).unwrap());

        assert_eq!(reads(modes), (8, 4));
        assert_eq!(reads(cap(2)), (2, 2));
        assert_eq!(reads(cap(6)), (6, 4));
        assert_eq!(reads(cap(16)), (8, 4));
    }

    #[test]
    fn a_cap_changes_only_the_reads_at_once() {
        let modes = JobModes::default();
        let capped = modes.capped(NonZeroUsize::MIN);

        assert_eq!(capped.backfill.batch, modes.backfill.batch);
        assert_eq!(capped.live.batch, modes.live.batch);
    }
}
