//! The one door to native code: the native component `unsafe` of every host's kernel.
//! `locket:programs/unsafe` runs any program as `root`, for the components of its own host that
//! import it. `locket:programs/login` is the way into a host: `user@host` becomes `user` here, if
//! the declaration lists `user` among this host's users, and the locket's own key becomes `root`,
//! with any declaration or none.
//!
//! It has no login code, but runs the host's own login ([`System`]). So what a user leaves running
//! lives as long as after any login on that system: closing the terminal hangs up what is on it,
//! and no more.

use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use futures::future::{self, BoxFuture};
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use kernel::{Handle, Message, Native};
use schema::kernel::{Exit, State};
use schema::programs::{Command, LOGIN, Login, Run, Size};
use schema::{Caller, Error, Interface, Name, Request, Transient, declaration};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

mod proc;
mod system;

pub use proc::{Proc, Process, Screen, Shown, SystemProc};
pub use system::System;

/// The user that the locket's own key logs in as.
const ROOT: &str = "root";

type Stream = BoxStream<'static, schema::Result<Bytes>>;

/// The native component `unsafe` of a host.
pub struct Unsafe {
    kernel: Handle,
    proc: Arc<dyn Proc>,
    system: System,
    /// How many logins this process has opened, which tells their units apart.
    logins: AtomicU64,
    state: watch::Sender<State>,
}

impl fmt::Debug for Unsafe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Unsafe")
            .field("system", &self.system)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
enum Refused {
    #[error(transparent)]
    User(declaration::Refused),
    #[error("this host has no declaration")]
    Undeclared,
    #[error("`{0}` is not a user")]
    Component(Caller),
    #[error("`{0}` is not a component of this host")]
    Elsewhere(Caller),
    #[error("`unsafe` does not handle `{function}` of `{interface}`")]
    Unknown {
        interface: Interface,
        function: String,
    },
    #[error("expected a call with {expected} streams, found {found}")]
    Streams {
        expected: usize,
        found: usize,
    },
    #[error("failed to start `{program}`")]
    Unstarted {
        program: String,
        #[source]
        source: io::Error,
    },
}

impl Transient for Refused {
    fn is_transient(&self) -> bool {
        match self {
            Refused::Undeclared => true,
            Refused::Unstarted { source, .. } => source.is_transient(),
            _ => false,
        }
    }
}

impl Unsafe {
    /// Returns the component of the host this process runs on.
    #[must_use]
    pub fn new(kernel: Handle) -> Unsafe {
        Unsafe::with(kernel, SystemProc, System::this())
    }

    /// Returns the component of a host that runs `system` and whose programs `proc` runs.
    #[must_use]
    pub fn with(kernel: Handle, proc: impl Proc, system: System) -> Unsafe {
        Unsafe {
            kernel,
            proc: Arc::new(proc),
            system,
            logins: AtomicU64::new(0),
            state: watch::Sender::new(State::Running),
        }
    }

    fn answer(
        &self,
        caller: &Caller,
        interface: &Interface,
        function: &str,
        message: Message,
    ) -> schema::Result<Message> {
        let streams = if calls::<Run>(interface, function) {
            let run = message.try_map(|value| schema::decode::<Run>(&value))?;
            let [input] = streams(run.streams)?;
            local(self.kernel.host(), caller)?;
            self.run(run.value.command, input)?
        } else if calls::<Login>(interface, function) {
            let login = message.try_map(|value| schema::decode::<Login>(&value))?;
            let [input, sizes] = streams(login.streams)?;
            self.login(caller, login.value, input, sizes)?
        } else {
            return Err(Error::from(Refused::Unknown {
                interface: interface.clone(),
                function: function.to_owned(),
            }));
        };
        Ok(Message {
            value: schema::encode(&()),
            streams: streams.into(),
        })
    }

    /// Starts `command`, which reads `input`, and returns its output, its errors and how it ends.
    fn run(&self, command: Command, input: Stream) -> Result<[Stream; 3], Refused> {
        let program = command.program.clone();
        let process = self.proc.spawn(command);
        let process = process.map_err(|source| Refused::Unstarted { program, source })?;
        let feeding = AbortOnDropHandle::new(tokio::spawn(proc::fed(input, process.stdin)));
        let status = process.status.inspect(move |_| drop(feeding));
        Ok([
            proc::chunks(process.stdout),
            proc::chunks(process.stderr),
            ended(status.boxed()),
        ])
    }

    /// Starts the host's own login for `caller`, and returns its output, its errors and how it
    /// ends.
    fn login(
        &self,
        caller: &Caller,
        login: Login,
        input: Stream,
        sizes: Stream,
    ) -> Result<[Stream; 3], Refused> {
        let user = self.user(caller)?;
        let Login { program, screen } = login;
        let kind = screen.as_ref().map(|screen| screen.kind.as_str());
        let opened = self.logins.fetch_add(1, Ordering::Relaxed);
        let unit = format!("{LOGIN}{}-{opened}", std::process::id());
        let command = (self.system).login(&unit, &user, &program.join(" "), kind);
        tracing::info!("`{caller}` logs in as `{user}`");
        let Some(screen) = screen else {
            return self.run(command, input);
        };
        let program = command.program.clone();
        let sizes = sizes.filter_map(async |size| schema::decode::<Size>(&size.ok()?).ok());
        let screen = Screen {
            size: screen.size,
            sizes: sizes.boxed(),
            input,
        };
        let shown = self.proc.show(command, screen);
        let shown = shown.map_err(|source| Refused::Unstarted { program, source })?;
        Ok([shown.output, stream::empty().boxed(), ended(shown.status)])
    }

    /// Returns the user of this host that `caller` is.
    fn user(&self, caller: &Caller) -> Result<String, Refused> {
        let user = match caller {
            Caller::Holder => return Ok(ROOT.to_owned()),
            Caller::Component(_) => return Err(Refused::Component(caller.clone())),
            Caller::User { user, .. } => user,
        };
        let declaration = self.kernel.declarations().borrow().clone();
        let declaration = declaration.ok_or(Refused::Undeclared)?;
        let host = self.kernel.host();
        declaration.has(host, user).map_err(Refused::User)?;
        Ok(user.to_string())
    }
}

impl Native for Unsafe {
    fn handle(
        &self,
        from: Caller,
        interface: &Interface,
        function: &str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>> {
        future::ready(self.answer(&from, interface, function, message)).boxed()
    }

    fn state(&self) -> watch::Receiver<State> {
        self.state.subscribe()
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        future::ready(()).boxed()
    }
}

/// Checks that `caller` is a component of `host`, this one. A component may call what its world
/// imports on any host, and a host runs nothing as `root` for another.
fn local(host: &Name, caller: &Caller) -> Result<(), Refused> {
    match caller.placement() {
        Some(placement) if placement.host == *host => Ok(()),
        _ => Err(Refused::Elsewhere(caller.clone())),
    }
}

fn calls<R: Request>(interface: &Interface, function: &str) -> bool {
    R::INTERFACE.serves(interface) && function == R::FUNCTION
}

fn streams<const N: usize>(streams: Vec<Stream>) -> Result<[Stream; N], Refused> {
    <[Stream; N]>::try_from(streams).map_err(|streams| Refused::Streams {
        expected: N,
        found: streams.len(),
    })
}

/// Returns one chunk, once the program has ended. Dropping it before then ends the program.
fn ended(status: BoxFuture<'static, io::Result<Exit>>) -> Stream {
    let ended = status.map(|exit| match exit {
        Ok(exit) => Ok(Bytes::from(schema::encode(&exit))),
        Err(error) => Err(Error::Retry(error.to_string())),
    });
    stream::once(ended).boxed()
}

#[cfg(test)]
mod tests {
    use schema::Placement;

    use super::*;

    #[test]
    fn a_host_runs_programs_as_root_for_its_own_components_alone() {
        let [this, other] = ["this-host", "other-host"].map(Name::from_static);
        let component = |host: &Name| {
            Caller::Component(Placement {
                component: Name::from_static("component"),
                host: host.clone(),
            })
        };
        let user = Caller::User {
            user: "user".parse().expect("a user's name"),
            host: this.clone(),
        };
        assert!(local(&this, &component(&this)).is_ok());
        for caller in [component(&other), Caller::Holder, user] {
            assert!(local(&this, &caller).is_err(), "{caller}");
        }
    }
}
