//! [`Tasks`]: the tasks a simulation runs beside its kernels, which it owns.

use parking_lot::Mutex;
use tokio::task::JoinSet;

use crate::error::{Error, Result};

/// The tasks a simulation runs beside its kernels: the internet's services and each connection they
/// accept, each challenge the ACME directory validates, each program a host runs, and each machine
/// that reboots or is created.
#[derive(Debug, Default)]
pub struct Tasks(Mutex<JoinSet<Result<()>>>);

impl Tasks {
    pub(crate) fn spawn(&self, task: impl Future<Output = Result<()>> + Send + 'static) {
        self.0.lock().spawn(task);
    }

    /// Removes each task that has ended.
    pub fn reap(&self) -> Result<()> {
        loop {
            let ended = self.0.lock().try_join_next();
            match ended {
                None => return Ok(()),
                Some(Err(error)) if error.is_panic() => return Err(Error::Task(error)),
                Some(Ok(Err(error))) => return Err(error),
                Some(_) => {}
            }
        }
    }
}
