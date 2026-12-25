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

use futures::future::{self, BoxFuture};
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, Stream, StreamExt as _, TryFutureExt as _, TryStreamExt as _};
use kernel::{Body, Called, Message, Native, body_of, items_of};
use schema::kernel::Exit;
use schema::programs::{Command, Input, LOGIN, Login, Output, Run};
use schema::{Caller, Error, Transient};

mod proc;
mod system;

use proc::Running;
pub use proc::{Proc, Process, Screen, Shown, SystemProc};
pub use system::System;

/// The user that the locket's own key logs in as.
const ROOT: &str = "root";

/// The native component `unsafe` of a host.
pub struct Unsafe {
    proc: Arc<dyn Proc>,
    system: System,
    /// How many logins this process has opened, which tells their units apart.
    logins: AtomicU64,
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
    #[error("`{0}` is not a user")]
    Component(Caller),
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
            Refused::Unstarted { source, .. } => source.is_transient(),
            Refused::Component(_) => false,
        }
    }
}

impl Unsafe {
    /// Returns the component of the host this process runs on.
    #[must_use]
    pub fn this() -> Unsafe {
        Unsafe::with(SystemProc, System::this())
    }

    /// Returns the component of a host that runs `system` and whose programs `proc` runs.
    #[must_use]
    pub fn with(proc: impl Proc, system: System) -> Unsafe {
        Unsafe {
            proc: Arc::new(proc),
            system,
            logins: AtomicU64::new(0),
        }
    }

    fn answer(&self, called: Called) -> schema::Result<Message> {
        let body = if let Some(Run { command }) = called.read()? {
            let input = called.message.body;
            whole(self.start(command)?.run(input, future::ready(())))
        } else if let Some(login) = called.read()? {
            let input = items_of(called.message.body).boxed();
            self.login(&called.caller, login, input)?
        } else {
            return Err(called.unhandled());
        };
        Ok(Message {
            value: schema::encode(&()),
            body,
        })
    }

    fn start(&self, command: Command) -> Result<Process, Refused> {
        let program = command.program.clone();
        let process = self.proc.spawn(command);
        process.map_err(|source| Refused::Unstarted { program, source })
    }

    /// Starts the host's own login for `caller`, and returns what it writes and how it ends.
    fn login(
        &self,
        caller: &Caller,
        login: Login,
        input: BoxStream<'static, schema::Result<Input>>,
    ) -> Result<Body, Refused> {
        let user = match caller {
            Caller::Holder => ROOT.to_owned(),
            Caller::User { user, .. } => user.to_string(),
            Caller::Component(_) => return Err(Refused::Component(caller.clone())),
        };
        let Login { program, screen } = login;
        let kind = screen.as_ref().map(|screen| screen.kind.as_str());
        let opened = self.logins.fetch_add(1, Ordering::Relaxed);
        let unit = format!("{LOGIN}{}-{opened}", std::process::id());
        let command = (self.system).login(&unit, &user, &program.join(" "), kind);
        tracing::info!("`{caller}` logs in as `{user}`");
        let Some(screen) = screen else {
            let bytes = input.try_filter_map(|input| {
                future::ready(Ok(match input {
                    Input::Bytes(bytes) => Some(bytes.into()),
                    Input::Resize(_) => None,
                }))
            });
            let process = self.start(command)?;
            let hang_up = self.system.hang_up(&unit, process.id);
            let hang_up = done(Arc::clone(&self.proc), hang_up);
            return Ok(whole(process.run(bytes.boxed(), hang_up)));
        };
        let program = command.program.clone();
        let screen = Screen {
            size: screen.size,
            input,
        };
        let shown = self.proc.show(command, screen);
        let shown = shown.map_err(|source| Refused::Unstarted { program, source })?;
        let output = shown.output.map_ok(|bytes| Output::Stdout(bytes.into()));
        Ok(ending(
            output,
            shown
                .status
                .map_err(|error| Error::Retry(error.to_string())),
        ))
    }
}

impl Native for Unsafe {
    fn handle(&self, called: Called) -> BoxFuture<'static, schema::Result<Message>> {
        future::ready(self.answer(called)).boxed()
    }
}

/// Runs `command` to its end.
async fn done(proc: Arc<dyn Proc>, command: Command) {
    let ended = match proc.spawn(command) {
        Ok(process) => process.output(stream::empty().boxed()),
        Err(error) => return tracing::warn!("failed to hang up a login: {error}"),
    };
    if let Err(error) = ended.try_for_each(async |_| Ok(())).await {
        tracing::warn!("failed to hang up a login: {error}");
    }
}

/// Returns the body of what a program writes, and then of how it ended.
fn whole(running: Running) -> Body {
    let stdout = running.stdout.map_ok(|bytes| Output::Stdout(bytes.into()));
    let stderr = running.stderr.map_ok(|bytes| Output::Stderr(bytes.into()));
    ending(stream::select(stdout, stderr), running.ended)
}

fn ending(
    output: impl Stream<Item = schema::Result<Output>> + Send + 'static,
    ended: impl Future<Output = schema::Result<Exit>> + Send + 'static,
) -> Body {
    body_of(output.chain(stream::once(ended.map_ok(Output::Ended))))
}
