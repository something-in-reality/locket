//! The way into a host: `locket:login/login`, answered by the native component `login` of every
//! host's kernel, which registers it ([`kernel::Native`]).
//!
//! A user logs in as themselves. The kernel says who calls ([`Caller`]), so a call names no user:
//! `alice@laptop` becomes `alice` here, if the declaration lists `alice` among this host's users. The
//! locket's own key becomes `root`. That is for recovery, so nothing it needs is in the declaration: a
//! host answers it with a declaration of another version, one that lists no users, or none.
//!
//! This crate has no login code. It runs the host's own login, `systemd-run` with the service `login`
//! of PAM on NixOS, and `login` and `su` on macOS ([`System`]). What a user leaves running thus lives as
//! long as after any login on that system: closing the terminal hangs up what is on it, and no more.
//!
//! # Examples
//!
//! Registering the login of a host's kernel:
//!
//! ```no_run
//! use identity::{Credential, Host};
//! use kernel::{Directories, Kernel};
//! use login::Login;
//! use schema::native;
//!
//! # async fn run(
//! #     credential: Credential<Host>,
//! #     endpoint: net::Endpoint,
//! #     directories: Directories,
//! # ) -> Result<(), Box<dyn std::error::Error>> {
//! let kernel = Kernel::host(credential, endpoint, directories)
//!     .native(native::LOGIN, Login::new)
//!     .start()
//!     .await?;
//! # Ok(())
//! # }
//! ```

use std::fmt;
use std::io;
use std::pin::Pin;

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _, TryStreamExt as _, future, stream};
use kernel::{Handle, Message, Native, Screen};
use schema::kernel::State;
use schema::login::{Run, Size};
use schema::{Caller, Error, Interface, Request as _, Site, Transient, connection};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::watch;
use tokio_util::io::{ReaderStream, StreamReader};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::component::Linker;

mod system;

pub use system::System;

/// The user that the locket's own key logs in as.
const ROOT: &str = "root";

/// The native component `login` of a host.
pub struct Login {
    kernel: Handle,
    system: System,
    state: watch::Sender<State>,
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login")
            .field("system", &self.system)
            .finish_non_exhaustive()
    }
}

/// Why no login is opened.
#[derive(Debug, thiserror::Error)]
enum Refused {
    /// The declaration gives this host no such user.
    #[error(transparent)]
    User(connection::Refused),
    /// This host has no declaration, so it has no users.
    #[error("this host has no declaration")]
    Undeclared,
    /// A component calls, which is no user.
    #[error("`{0}` is not a user")]
    Component(Caller),
    /// The call is none of `locket:login/login`.
    #[error("`login` does not handle `{function}` of `{interface}`")]
    Unknown {
        /// The interface called.
        interface: Interface,
        /// The function called.
        function: String,
    },
    /// The call does not carry the streams of a [`Run`].
    #[error("expected a call with 2 streams, found {0}")]
    Streams(usize),
    /// The host's own login does not start.
    #[error("failed to start a login")]
    Unstarted(#[source] io::Error),
}

impl Transient for Refused {
    fn is_transient(&self) -> bool {
        matches!(self, Refused::Undeclared | Refused::Unstarted(_))
    }
}

impl Login {
    /// Returns the login of the host this program runs on.
    #[must_use]
    pub fn new(kernel: Handle) -> Login {
        Login::with_system(kernel, System::this())
    }

    /// Returns the login of a host that runs `system`.
    #[must_use]
    pub fn with_system(kernel: Handle, system: System) -> Login {
        Login {
            kernel,
            system,
            state: watch::Sender::new(State::Running),
        }
    }

    /// Returns the user of this host that `caller` is.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::User`] for a user this host does not have, [`Refused::Undeclared`] while it
    /// has no declaration, and [`Refused::Component`] for a component.
    fn user(&self, caller: &Caller) -> Result<String, Refused> {
        let user = match caller {
            Caller::Operator => return Ok(ROOT.to_owned()),
            Caller::Component(_) => return Err(Refused::Component(caller.clone())),
            Caller::User { user, .. } => user,
        };
        let Site::Host(host) = self.kernel.site() else {
            return Err(Refused::Component(caller.clone()));
        };
        let declaration = self.kernel.declarations().borrow().clone();
        let declaration = declaration.ok_or(Refused::Undeclared)?;
        declaration.has(host, user).map_err(Refused::User)?;
        Ok(user.to_string())
    }

    /// Answers the call `function` of `interface` that `caller` made with `message`: starts the
    /// host's login for them, and returns its output, its errors and how it ends.
    ///
    /// # Errors
    ///
    /// Returns [`Refused`], as a request returns it, and [`Error::Reject`] for a value that is no
    /// [`Run`].
    fn answer(
        &self,
        caller: &Caller,
        interface: &Interface,
        function: &str,
        message: Message,
    ) -> schema::Result<Message> {
        if !Run::INTERFACE.serves(interface) || function != Run::FUNCTION {
            return Err(Error::from(Refused::Unknown {
                interface: interface.clone(),
                function: function.to_owned(),
            }));
        }
        let user = self.user(caller)?;
        let run = message.try_map(|value| schema::decode::<Run>(&value))?;
        let Run { program, screen } = run.value;
        let [input, sizes] = <[_; 2]>::try_from(run.streams)
            .map_err(|streams: Vec<_>| Refused::Streams(streams.len()))?;
        let kind = screen.as_ref().map(|screen| screen.kind.as_str());
        let command = self.system.login(&user, &program.join(" "), kind);
        tracing::info!("`{caller}` logs in as `{user}`");
        let proc = self.kernel.proc();
        let (output, errors, status) = if let Some(screen) = screen {
            let size = screen.size;
            let sizes = sizes.filter_map(async |size| schema::decode::<Size>(&size.ok()?).ok());
            let sizes = sizes.boxed();
            let screen = Screen { size, sizes, input };
            let shown = proc.show(command, screen).map_err(Refused::Unstarted)?;
            (shown.output, stream::empty().boxed(), shown.status)
        } else {
            let process = proc.spawn(command).map_err(Refused::Unstarted)?;
            let typing = AbortOnDropHandle::new(tokio::spawn(typed(input, process.stdin)));
            let status = process.status.inspect(move |_| drop(typing));
            (
                chunks(process.stdout),
                chunks(process.stderr),
                status.boxed(),
            )
        };
        let exit = status.map(|exit| match exit {
            Ok(exit) => Ok(Bytes::from(schema::encode(&exit))),
            Err(error) => Err(Error::Retry(error.to_string())),
        });
        Ok(Message {
            value: schema::encode(&()),
            streams: vec![output, errors, stream::once(exit).boxed()],
        })
    }
}

impl Native for Login {
    /// Defines nothing: a component is no user, so none logs in.
    fn add_to_linker(&self, _: &mut Linker<kernel::State>) -> wasmtime::Result<()> {
        Ok(())
    }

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

/// Writes `input` to `stdin` until it ends or the program no longer reads it, then closes it.
async fn typed(
    input: BoxStream<'static, schema::Result<Bytes>>,
    mut stdin: Pin<Box<dyn AsyncWrite + Send>>,
) {
    let mut input = StreamReader::new(input.map_err(io::Error::other));
    // A program may end before it reads all of its input.
    drop(tokio::io::copy_buf(&mut input, &mut stdin).await);
    drop(stdin.shutdown().await);
}

/// Returns the bytes read from `read`, up to its end or its first error.
fn chunks(read: Pin<Box<dyn AsyncRead + Send>>) -> BoxStream<'static, schema::Result<Bytes>> {
    let chunks = ReaderStream::new(read).map_err(|error| Error::Retry(error.to_string()));
    chunks.boxed()
}
