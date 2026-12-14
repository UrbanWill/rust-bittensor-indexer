use crate::config::ConfigError;
use bt_chain::ConnectError;
use bt_domain::{Disposition, HasDisposition};
use bt_ingest::{StartError, TaskFailed};
use bt_store::StoreError;
use std::fmt;
use std::net::SocketAddr;
use std::process::ExitCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Failed,
    StopCut,
    StartFailed,
    Locked,
    Config,
}

impl Exit {
    pub const CODES: [(u8, &str); 7] = [
        (0, "done, or stopped on a signal in time"),
        (Exit::Failed.code(), "failed while it ran"),
        (2, "the arguments do not parse"),
        (
            Exit::StopCut.code(),
            "a stop on a signal was cut off by the shutdown deadline or a second signal",
        ),
        (
            Exit::StartFailed.code(),
            "the start failed: the database, its schema, the node, or the listen address",
        ),
        (
            Exit::Locked.code(),
            "another ingest holds the lock of the database",
        ),
        (
            Exit::Config.code(),
            "the settings do not load, or contradict what the database holds",
        ),
    ];

    pub fn of(err: &anyhow::Error) -> Exit {
        if err.is::<TaskFailed>() {
            return Exit::Failed;
        }
        if err.is::<StopCut>() {
            return Exit::StopCut;
        }
        for cause in err.chain() {
            if cause.is::<ConfigError>()
                || cause.is::<WrongRole>()
                || matches!(
                    cause.downcast_ref::<StartError>(),
                    Some(StartError::Changed { .. })
                )
            {
                return Exit::Config;
            }
            if let Some(err) = cause.downcast_ref::<StoreError>() {
                match err {
                    StoreError::IngestRunning => return Exit::Locked,
                    StoreError::Version(_) => return Exit::StartFailed,
                    err if err.disposition() == Disposition::Retry => return Exit::StartFailed,
                    _ => {}
                }
            }
            if cause.is::<ConnectError>() {
                return Exit::StartFailed;
            }
        }
        if err.is::<Step>() {
            return Exit::StartFailed;
        }
        Exit::Failed
    }

    pub const fn code(self) -> u8 {
        match self {
            Exit::Failed => 1,
            Exit::StopCut => 3,
            Exit::StartFailed => 69,
            Exit::Locked => 75,
            Exit::Config => 78,
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> ExitCode {
        ExitCode::from(exit.code())
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Step {
    TakeLock,
    ConnectDatabase,
    CheckSchema,
    RecordJobs,
    LoadSpecs,
    ConnectNode,
    ReadHead,
    SetUp(&'static str),
    Listen(SocketAddr),
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::TakeLock => f.write_str("cannot take the ingest lock"),
            Step::ConnectDatabase => f.write_str("cannot connect to the database"),
            Step::CheckSchema => f.write_str("cannot check the schema version"),
            Step::RecordJobs => f.write_str("cannot record which jobs run"),
            Step::LoadSpecs => f.write_str("cannot load the spec table"),
            Step::ConnectNode => f.write_str("cannot connect to the node"),
            Step::ReadHead => f.write_str("cannot read the finalized head"),
            Step::SetUp(job) => write!(f, "cannot set up {job}"),
            Step::Listen(addr) => write!(f, "cannot listen on {addr}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum StopCut {
    #[error("stopped at once on a second signal, before the tasks ended")]
    SecondSignal,
    #[error("the shutdown deadline passed before every task ended")]
    Deadline,
}

#[derive(Debug, thiserror::Error)]
#[error(
    "database.read_url connects as role `{role}`, which can write table `{table}`. `serve` takes \
     a role that only reads, such as the reader of deploy/roles.sql"
)]
pub(crate) struct WrongRole {
    pub role: String,
    pub table: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;
    use bt_ingest::{RunnerError, Task};

    fn of(err: impl Into<anyhow::Error>) -> u8 {
        Exit::of(&err.into()).code()
    }

    #[test]
    fn each_kind_of_failure_has_its_own_code() {
        let task = || TaskFailed {
            task: Task::Write { job: "prices" },
            error: RunnerError::UpstreamClosed,
        };
        let held: anyhow::Result<()> = Err(StoreError::IngestRunning.into());
        let node: anyhow::Result<()> = Err(anyhow::anyhow!("refused"));
        let changed = StartError::Changed {
            worker: "epochs",
            stored: bt_domain::Start::Head,
            configured: bt_domain::Start::Full,
        };
        let set_up: anyhow::Result<()> = Err(changed.into());

        assert_eq!(of(task()), 1);
        assert_eq!(of(anyhow::anyhow!("a bug")), 1);
        assert_eq!(of(StopCut::SecondSignal), 3);
        assert_eq!(of(StopCut::Deadline), 3);
        assert_eq!(of(node.context(Step::ConnectNode).unwrap_err()), 69);
        assert_eq!(of(held.context(Step::TakeLock).unwrap_err()), 75);
        assert_eq!(of(set_up.context(Step::SetUp("epochs")).unwrap_err()), 78);
        assert_eq!(of(Box::new(figment::Error::from("bad".to_owned()))), 78);
        let role = WrongRole {
            role: "bt".to_owned(),
            table: "checkpoint".to_owned(),
        };
        assert_eq!(of(role), 78);
    }
}
