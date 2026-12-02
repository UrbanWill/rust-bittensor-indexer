//! What the runner does after an error.

/// What the runner does after an error. Every error enum maps each variant to one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// Try the same call again.
    Retry,
    /// Stop the job that hit the error. Other jobs keep running.
    StopJob,
    /// Stop the whole process.
    StopProcess,
}
