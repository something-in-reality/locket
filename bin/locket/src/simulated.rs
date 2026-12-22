//! [`Simulated`], the machine that the command runs on in a simulation.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use schema::Name;
use simulation::Hosts;

use crate::{Kernels, Machine, OperatorKernel, Release, Terminal};

/// The name of the key file in the root of the machine.
const KEY: &str = "key";

/// The user the command runs as.
const USER: &str = "operator";

/// The machine that the command runs on in a simulation: one of its hosts, or a machine beside
/// them. Its programs, and the network and the clock of its kernels, are the simulation's.
#[derive(Debug, Clone)]
pub struct Simulated {
    /// The simulation's hosts.
    pub hosts: Arc<Hosts>,
    /// The machine's name.
    pub machine: Name,
    /// The machine's root, which contains the key file, `key`.
    pub root: PathBuf,
}

impl Simulated {
    /// Returns the machine with `terminal` as its terminal, whose kernels keep their state in
    /// `state/<state>` under its root.
    #[must_use]
    pub fn machine(&self, state: &str, terminal: Arc<dyn Terminal>) -> Machine {
        Machine {
            working: self.root.clone(),
            key: Ok(self.root.join(KEY)),
            user: Ok(USER.to_owned()),
            proc: Arc::new(self.hosts.programs(&self.machine, &self.root)),
            root: self.root.clone(),
            state: Ok(self.root.join("state").join(state)),
            release: Ok(Release {
                components: self.hosts.release().to_owned(),
            }),
            kernels: Arc::new(self.clone()),
            terminal,
        }
    }
}

impl Kernels for Simulated {
    /// Creates the operator's kernel on the simulation's network, clock and internet, with the
    /// machine's programs.
    fn bind(&self, kernel: OperatorKernel) -> BoxFuture<'_, Result<kernel::Builder>> {
        async move {
            let OperatorKernel {
                locket,
                seed,
                relay,
                components,
                directories,
            } = kernel;
            let machine = (&self.machine, self.root.as_path());
            let bound =
                self.hosts
                    .operator(machine, (locket, seed), relay, components, directories);
            Ok(bound.await?)
        }
        .boxed()
    }
}
