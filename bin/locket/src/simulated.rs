//! [`Simulated`], the machine that the command runs on in a simulation.

use std::any::Any;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use bytes::Bytes;
use clap::Parser as _;
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _, TryFutureExt as _, stream};
use identity::{RelayUrl, SecretKey};
use schema::{Name, UserName};
use simulation::Hosts;
use tokio::io::AsyncWrite;
use zeroize::Zeroizing;

use crate::{Arguments, Attached, Connection, Exit, Kernels, Machine, Release, Terminal, report};

/// The bytes that the socket of a host's kernel keeps in each direction.
const SOCKET: usize = 64 << 10;

/// One of a simulation's hosts, as the machine that the command runs on. Its programs, its files, its
/// `locketd`, and the network and the clock are the simulation's.
#[derive(Debug, Clone)]
pub struct Simulated {
    /// The simulation's hosts.
    pub hosts: Arc<Hosts>,
    /// The machine's name.
    pub host: Name,
    /// The user who runs the command.
    pub user: UserName,
    /// The path of the locket's key, which the machine need not have.
    pub key: PathBuf,
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    /// Its exit code.
    pub code: u8,
    /// What it wrote to standard output, without styles.
    pub out: String,
    /// What it wrote to standard error, without styles, and the error that it ended with.
    pub err: String,
}

impl Simulated {
    /// Runs `locket` with `arguments` in the directory `files`, with `input` as its standard input and
    /// no terminal.
    ///
    /// # Errors
    ///
    /// Returns an error if the files of the machine's store cannot be written.
    pub async fn run(&self, files: &Path, arguments: &[&str], input: &[u8]) -> io::Result<Ran> {
        // A machine that has not started has a store all the same.
        let root = self.hosts.directories(&self.host).root;
        self.hosts.nix().root(&self.host, root)?;
        let terminal = Piped {
            input: Bytes::copy_from_slice(input),
            ..Piped::default()
        };
        let words = [OsString::from("locket"), "-C".into(), files.into()];
        let words = words.into_iter().chain(arguments.iter().map(Into::into));
        let ended = match Arguments::try_parse_from(words) {
            Ok(arguments) => {
                let machine = self.machine(Arc::new(terminal.clone()));
                let ran = Box::pin(crate::run(arguments, &machine)).await;
                ran.map_err(|error| (Exit::from(&error), report(&error)))
            }
            Err(error) => Err((Exit::Usage, error.to_string())),
        };
        let (exit, error) = match ended {
            Ok(exit) => (exit, String::new()),
            Err(ended) => ended,
        };
        Ok(Ran {
            code: exit.into(),
            out: terminal.out.text(),
            err: terminal.err.text() + &anstream::adapter::strip_str(&error).to_string(),
        })
    }

    /// Returns the machine with `terminal` as its terminal.
    #[must_use]
    pub fn machine(&self, terminal: Arc<dyn Terminal>) -> Machine {
        let root = self.hosts.directories(&self.host).root;
        Machine {
            working: root.clone(),
            key: Ok(self.key.clone()),
            proc: Arc::new(self.hosts.programs(&self.host, &root)),
            root,
            release: Ok(Release {
                components: self.hosts.release().to_owned(),
            }),
            kernels: Arc::new(self.clone()),
            terminal,
        }
    }
}

impl Kernels for Simulated {
    fn local(&self) -> BoxFuture<'_, io::Result<Box<dyn Connection>>> {
        let connection = self.hosts.kernel(&self.host).map(|kernel| {
            let (program, socket) = tokio::io::duplex(SOCKET);
            let user = self.user.clone();
            tokio::spawn(async move { kernel.answer(user, socket).await });
            Box::new(program) as Box<dyn Connection>
        });
        let connection = connection.ok_or_else(|| io::ErrorKind::NotFound.into());
        std::future::ready(connection).boxed()
    }

    fn endpoint(
        &self,
        key: SecretKey,
        _relay: Option<RelayUrl>,
    ) -> BoxFuture<'_, net::Result<net::Endpoint>> {
        let bound = self.hosts.endpoint(key, BTreeSet::new());
        let bound = bound.map_err(|error| match error {
            simulation::Error::Endpoint(error) => error,
            error => unreachable!("an endpoint of the simulation only fails to bind: {error}"),
        });
        bound.boxed()
    }
}

/// Standard input, output and error that are pipes.
#[derive(Clone, Default)]
struct Piped {
    input: Bytes,
    out: Pipe,
    err: Pipe,
}

impl Terminal for Piped {
    fn out(&self) -> Box<dyn Write + Send> {
        Box::new(self.out.clone())
    }

    fn err(&self) -> Box<dyn Write + Send> {
        Box::new(self.err.clone())
    }

    fn line(&self, _prompt: &str, _echo: bool) -> io::Result<Option<Zeroizing<String>>> {
        Ok(None)
    }

    fn input(&self) -> io::Result<Zeroizing<Vec<u8>>> {
        Ok(Zeroizing::new(self.input.to_vec()))
    }

    fn is_terminal(&self) -> bool {
        false
    }

    fn attach(&self) -> io::Result<Attached> {
        Ok(Attached {
            screen: None,
            sizes: stream::empty().boxed(),
            input: stream::iter([Ok(self.input.clone())]).boxed(),
            output: Box::pin(self.out.clone()),
            errors: Box::pin(self.err.clone()),
        })
    }

    fn raw(&self) -> io::Result<Box<dyn Any + Send>> {
        Ok(Box::new(()))
    }
}

/// What a command writes, kept.
#[derive(Clone, Default)]
struct Pipe(Arc<Mutex<Vec<u8>>>);

impl Pipe {
    /// Returns the text so far, without styles.
    fn text(&self) -> String {
        let written = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let text = String::from_utf8_lossy(&written);
        anstream::adapter::strip_str(&text).to_string()
    }
}

impl Write for Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut written = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        written.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl AsyncWrite for Pipe {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(self.get_mut().write(bytes))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
