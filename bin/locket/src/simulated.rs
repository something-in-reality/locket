//! [`Simulated`], the machine that the command runs on in a simulation.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use schema::Name;
use simulation::Hosts;

use crate::{Connection, Kernels, Local, Machine, OperatorKernel, Release, Terminal};

/// The user the command runs as.
const USER: &str = "alice";

/// The bytes that the socket of a host's kernel keeps in each direction.
const SOCKET: usize = 64 << 10;

/// The machine that the command runs on in a simulation: one of its hosts, or a machine beside
/// them. Its programs, and the network and the clock of its kernels, are the simulation's.
#[derive(Debug, Clone)]
pub struct Simulated {
    /// The simulation's hosts.
    pub hosts: Arc<Hosts>,
    /// The machine's name.
    pub machine: Name,
    /// The machine's root.
    pub root: PathBuf,
    /// The path of the key file, which may be outside the root.
    pub key: PathBuf,
}

impl Simulated {
    /// Returns the machine with `terminal` as its terminal, whose kernels keep their state in
    /// `state/<state>` under its root.
    #[must_use]
    pub fn machine(&self, state: &str, terminal: Arc<dyn Terminal>) -> Machine {
        Machine {
            working: self.root.clone(),
            key: Ok(self.key.clone()),
            proc: Arc::new(self.hosts.programs(&self.machine, &self.root)),
            root: self.root.clone(),
            state: Ok(self.root.join("state").join(state)),
            release: Ok(Release {
                components: self.hosts.release().to_owned(),
            }),
            kernels: Arc::new(self.clone()),
            local: Arc::new(self.clone()),
            terminal,
        }
    }
}

impl Local for Simulated {
    /// Connects to the kernel of the machine as [`USER`].
    fn connect(&self) -> BoxFuture<'_, io::Result<Box<dyn Connection>>> {
        let kernel = self.hosts.kernel(&self.machine);
        let connection = kernel.map(|kernel| {
            let (program, socket) = tokio::io::duplex(SOCKET);
            let user = USER.parse().expect("a user's name");
            tokio::spawn(async move { kernel.answer(user, socket).await });
            Box::new(program) as Box<dyn Connection>
        });
        let connection = connection.ok_or_else(|| io::ErrorKind::NotFound.into());
        std::future::ready(connection).boxed()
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
