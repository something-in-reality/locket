//! [`Tasks`]: the tasks a simulation starts beside its kernels, which it owns.

use parking_lot::Mutex;
use tokio::task::JoinSet;

/// The tasks a simulation starts beside its kernels: the internet's services and each
/// connection they accept, each challenge the ACME directory validates, each program a host runs,
/// and each machine that reboots or is created. They are aborted when the simulation is dropped.
/// A task that panics fails the test at the next wait ([`Sim::until`](crate::Sim::until)), or at
/// the check of the simulation's invariants once the test's body returns.
#[derive(Debug, Default)]
pub(crate) struct Tasks(Mutex<JoinSet<()>>);

impl Tasks {
    /// Starts `task`.
    pub(crate) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.0.lock().spawn(task);
    }

    /// Removes each task that has ended.
    ///
    /// # Panics
    ///
    /// Resumes the panic of a task that panicked.
    pub(crate) fn reap(&self) {
        loop {
            let ended = self.0.lock().try_join_next();
            match ended {
                None => return,
                Some(Err(error)) if error.is_panic() => {
                    std::panic::resume_unwind(error.into_panic());
                }
                Some(_) => {}
            }
        }
    }
}
