//! The command as a person types it: the one place that calls it.

use std::any::Any;
use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::UNIX_EPOCH;

use bytes::Bytes;
use clap::Parser as _;
use cli::{Arguments, Attached, Exit, Kernels, Machine, Refusal};
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _, TryFutureExt as _, stream};
use identity::{RelayUrl, SecretKey};
use manifest::HostFile;
use net::Message;
use net::local::{Duplex, Incoming};
use schema::key::Open;
use schema::programs::Input;
use schema::wire::Call;
use schema::{Name, Request, UserName};
use simulation::Hosts;
use tokio::io::AsyncWrite;
use zeroize::Zeroizing;

use crate::files::{LAPTOP, RELAY, USER};
use crate::nix::{self, Evaluated, NAME};
use crate::sealing;

/// The machines that a person types the command at.
#[derive(Clone)]
pub(crate) struct Command {
    pub(crate) hosts: Arc<Hosts>,
    /// The locket's key file, which the laptop alone has.
    pub(crate) key: PathBuf,
    /// The locket's directory.
    pub(crate) files: PathBuf,
    pub(crate) evaluated: Evaluated,
}

/// How a command ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Ran {
    pub(crate) code: u8,
    /// What it wrote to standard output, without styles.
    pub(crate) out: String,
    /// What it wrote to standard error, without styles, and the error that it ended with.
    pub(crate) err: String,
}

impl Command {
    /// Deploys the files from `host` at a terminal, where each resource that is lost is named, and the changes are
    /// agreed to.
    pub(crate) async fn deploy(&self, host: &str) -> Ran {
        let agrees = |prompt: &str| prompt.split('`').nth(1).unwrap_or("y").to_owned();
        let terminal = Terminal {
            answer: Some(Arc::new(agrees)),
            ..Terminal::default()
        };
        self.typed(USER, host, &["deploy"], terminal).await
    }

    /// Deploys the files from `host` without asking, and names each of `losing`.
    pub(crate) async fn deploy_losing(&self, host: &str, losing: &[&str]) -> Ran {
        let losing = losing.iter().flat_map(|&key| ["--losing", key]);
        let words: Vec<&str> = ["deploy", "--yes"].into_iter().chain(losing).collect();
        self.run(USER, host, &words, "").await
    }

    /// Deploys the files from `host` without a terminal at which to ask.
    pub(crate) async fn deploy_unasked(&self, host: &str) -> Ran {
        self.run(USER, host, &["deploy"], "").await
    }

    /// Deploys the files from `host` at a terminal, where `answer` is typed to what the command asks.
    /// Returns whether it ended as it should, and what it printed.
    pub(crate) async fn deploy_answered(&self, host: &str, answer: &str) -> (bool, String) {
        let (shown, answer) = (Written::default(), answer.to_owned());
        let terminal = Terminal {
            answer: Some(Arc::new(move |_| answer.clone())),
            out: shown.clone(),
            err: shown,
            ..Terminal::default()
        };
        let ran = self.typed(USER, host, &["deploy"], terminal).await;
        (ran.code == 0, ran.out)
    }

    /// Runs `program` on `to` by the locket's key, which the machine `from` has.
    pub(crate) async fn recover(&self, from: &str, to: &str, program: &str) -> Ran {
        self.run(USER, from, &["run", "--recover", to, program], "")
            .await
    }

    /// Writes the new app `name` at `host`, in a directory of its own beside the files.
    pub(crate) async fn new_app(&self, host: &str, name: &str) -> Ran {
        let there = Command {
            files: self.files.with_file_name("sources"),
            ..self.clone()
        };
        std::fs::create_dir_all(&there.files).expect("the sources' directory");
        there.run(USER, host, &["new", "app", name], "").await
    }

    pub(crate) async fn diff(&self, host: &str) -> Ran {
        self.run(USER, host, &["diff"], "").await
    }

    pub(crate) async fn login(&self, user: &str, from: &str, to: &str, program: &str) -> Ran {
        let words = ["run", to].into_iter().chain(program.split(' '));
        self.run(user, from, &words.collect::<Vec<_>>(), "").await
    }

    /// Runs `cat` on `to` as `user` of `from`, at a terminal that is closed once this is dropped.
    pub(crate) async fn stay(&self, user: &str, from: &str, to: &str) -> Ran {
        let terminal = Terminal {
            after: After::Nothing,
            ..Terminal::default()
        };
        self.typed(user, from, &["run", to, "cat"], terminal).await
    }

    /// Runs `program` on `to`, whose input fails after `input`.
    pub(crate) async fn cut(&self, from: &str, to: &str, program: &str, input: &str) -> Ran {
        let terminal = Terminal {
            input: Bytes::copy_from_slice(input.as_bytes()),
            after: After::Failure,
            ..Terminal::default()
        };
        self.typed(USER, from, &["run", to, program], terminal)
            .await
    }

    pub(crate) async fn log(&self, host: &str) -> Ran {
        self.run(USER, host, &["log"], "").await
    }

    /// Runs `locket log --follow` at `host`, and returns where it prints.
    pub(crate) fn follow(&self, host: &'static str) -> Written {
        let (command, terminal) = (self.clone(), Terminal::default());
        let out = terminal.out.clone();
        tokio::task::spawn_local(async move {
            let words = ["log", "--follow"];
            command.typed(USER, host, &words, terminal).await
        });
        out
    }

    /// Seals `value` as the file `path` of the files.
    pub(crate) async fn seal(&self, host: &str, path: &str, value: &str) -> Ran {
        self.run(USER, host, &["seal", path], value).await
    }

    /// Prints what the file `path` of the files holds, at `host`, which does not have the locket's key.
    pub(crate) async fn read(&self, user: &str, host: &str, path: &str) -> Ran {
        self.keyless().run(user, host, &["read", path], "").await
    }

    /// Returns the same machines without the locket's key.
    pub(crate) fn keyless(&self) -> Command {
        Command {
            key: self.files.join("absent"),
            ..self.clone()
        }
    }

    /// Seals the files again whose readers are others, at `host`.
    pub(crate) async fn seal_again(&self, host: &str) -> Ran {
        self.run(USER, host, &["seal"], "").await
    }

    /// Returns the bytes of the file `path` of the files.
    pub(crate) fn file(&self, path: &str) -> Vec<u8> {
        std::fs::read(self.files.join(path)).expect("a file")
    }

    /// Returns what the kernel of `to` answers `user` of `from` who asks it what the file `path` of the
    /// files holds.
    pub(crate) async fn open(
        &self,
        user: &str,
        from: &str,
        to: &str,
        path: &str,
    ) -> schema::Result<Vec<u8>> {
        let request = Open {
            sealed: self.file(path),
        };
        self.ask(user, from, Some(to), &request).await
    }

    /// Makes `request` as a program that `user` runs on `from`: of the kernel of `to`, or of the host that
    /// the declaration gives.
    pub(crate) async fn ask<R: Request>(
        &self,
        user: &str,
        from: &str,
        to: Option<&str>,
        request: &R,
    ) -> schema::Result<R::Response> {
        let machine = self.machine(user, from, Terminal::default());
        let connection = machine.kernels.local().await;
        let connection = connection.map_err(|error| schema::Error::Retry(error.to_string()))?;
        let answer = net::local::call(
            connection,
            Message::from(Call {
                component: None,
                host: to.map(|host| host.parse().expect("a host's name")),
                interface: R::INTERFACE,
                function: R::FUNCTION.to_owned(),
                values: schema::encode(request),
            }),
        );
        Ok(schema::decode(&answer.await?.value)?)
    }

    /// Prints the password of the backups of `host`.
    pub(crate) async fn password(&self, host: &str) -> Ran {
        let system = match host {
            LAPTOP => "nix-darwin",
            _ => "nixos",
        };
        let of = format!("{host}/{system}");
        self.run(USER, LAPTOP, &["key", "secret", NAME, &of, "backup"], "")
            .await
    }

    /// Writes what `host` needs to start with nobody to ask to `directory`, at the laptop.
    pub(crate) async fn credential(&self, host: &str, directory: &Path) -> Ran {
        let directory = directory.to_str().expect("a path of text");
        let words = ["key", "credential", host, directory];
        self.run(USER, LAPTOP, &words, "").await
    }

    /// Runs `locket` with `arguments` at `host`, as `user`, with `input` as its standard input and no
    /// terminal.
    /// Runs `locket` with `arguments` at `host`, as `user`, with `input` and then its end.
    pub(crate) async fn run(&self, user: &str, host: &str, arguments: &[&str], input: &str) -> Ran {
        let terminal = Terminal {
            input: Bytes::copy_from_slice(input.as_bytes()),
            ..Terminal::default()
        };
        self.typed(user, host, arguments, terminal).await
    }

    /// Runs `locket` with `arguments` at `host`, as `user`, at `terminal`: that of the host's own
    /// release or, where it says that the files lock another, as the binary does, that of this one.
    async fn typed(&self, user: &str, host: &str, arguments: &[&str], terminal: Terminal) -> Ran {
        let files = self.files.to_str().expect("a path of text");
        let mut machine = self.machine(user, host, terminal.clone());
        let ended = loop {
            let words = ["locket", "-C", files].into_iter();
            let words = words.chain(arguments.iter().copied());
            let arguments = match Arguments::try_parse_from(words) {
                Ok(arguments) => arguments,
                Err(error) => break Err((Exit::Usage, error.to_string())),
            };
            match Box::pin(cli::run(arguments, &machine)).await {
                Ok(exit) => break Ok(exit),
                Err(error) => {
                    let locked = Ok(nix::release(&self.evaluated.files()));
                    let another = matches!(error.downcast_ref(), Some(Refusal::Another(_)));
                    if !another || machine.format == locked {
                        break Err((Exit::from(&error), cli::report(&error)));
                    }
                    machine.format = locked;
                }
            }
        };
        let (exit, error) = match ended {
            Ok(exit) => (exit, String::new()),
            Err(ended) => ended,
        };
        Ran {
            code: exit.into(),
            out: terminal.out.text(),
            err: terminal.err.text() + &anstream::adapter::strip_str(&error).to_string(),
        }
    }

    /// Returns `host` as the machine that the command runs on, as `user` sits at `terminal`. Its programs,
    /// its files and its `locketd` are the simulation's.
    fn machine(&self, user: &str, host: &str, terminal: Terminal) -> Machine {
        let host: Name = host.parse().expect("a host's name");
        let root = self.hosts.directories(&host).root;
        // A machine that has not started has a store all the same.
        let store = self.hosts.nix().root(&host, root.clone());
        store.expect("the machine has a store");
        let file = root.join(HostFile::PATH.trim_start_matches('/'));
        let text = format!("locket = \"{NAME}\"\nhost = \"{host}\"\nrelay = \"{RELAY}\"\n");
        std::fs::create_dir_all(file.parent().expect("a directory")).expect("the directory");
        std::fs::write(file, text).expect("the host's file");
        Machine {
            working: root.clone(),
            key: Ok(match host.as_str() {
                LAPTOP => self.key.clone(),
                _ => self.key.with_file_name("absent"),
            }),
            proc: Arc::new(self.hosts.programs(&host, &root)),
            root,
            format: Ok(self.hosts.format(&host)),
            kernels: Arc::new(At {
                hosts: Arc::clone(&self.hosts),
                host,
                user: user.parse().expect("a user's name"),
            }),
            seal: sealing::seal,
            terminal: Arc::new(terminal),
            now: UNIX_EPOCH + self.hosts.clock().now(),
        }
    }
}

/// How a user reaches the kernels from a host.
#[derive(Debug)]
struct At {
    hosts: Arc<Hosts>,
    host: Name,
    user: UserName,
}

impl Kernels for At {
    fn local(&self) -> BoxFuture<'_, io::Result<Box<dyn Duplex>>> {
        let connection = self.hosts.kernel(&self.host).map(|kernel| {
            let (program, incoming) = Incoming::in_memory();
            let user = self.user.clone();
            tokio::spawn(async move { kernel.answer(user, incoming).await });
            Box::new(program) as Box<dyn Duplex>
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

/// What a person types to a prompt.
type Answer = dyn Fn(&str) -> String + Send + Sync;

/// What follows the input of a terminal.
#[derive(Debug, Clone, Copy, Default)]
enum After {
    #[default]
    End,
    /// Nothing until the terminal is closed, though more may be typed.
    Nothing,
    Failure,
}

/// Where the command reads and writes: a terminal at which a person types what `answer` says to each prompt,
/// or pipes where there is none.
#[derive(Clone, Default)]
struct Terminal {
    input: Bytes,
    after: After,
    answer: Option<Arc<Answer>>,
    out: Written,
    err: Written,
}

impl cli::Terminal for Terminal {
    fn out(&self) -> Box<dyn Write + Send> {
        Box::new(self.out.clone())
    }

    fn err(&self) -> Box<dyn Write + Send> {
        Box::new(self.err.clone())
    }

    fn line(&self, prompt: &str, _echo: bool) -> io::Result<Option<Zeroizing<String>>> {
        let Some(answer) = &self.answer else {
            return Ok(None);
        };
        let answer = answer(prompt);
        writeln!(self.err.clone(), "{prompt}{answer}")?;
        Ok(Some(Zeroizing::new(answer)))
    }

    fn input(&self) -> io::Result<Zeroizing<Vec<u8>>> {
        Ok(Zeroizing::new(self.input.to_vec()))
    }

    fn is_terminal(&self) -> bool {
        self.answer.is_some()
    }

    fn attach(&self) -> io::Result<Attached> {
        Ok(Attached {
            screen: None,
            input: {
                let input = stream::iter([Ok(Input::Bytes(self.input.to_vec()))]);
                let failed = || schema::Error::Reject("the disk is gone".to_owned());
                match self.after {
                    After::End => input.boxed(),
                    After::Nothing => input.chain(stream::pending()).boxed(),
                    After::Failure => input.chain(stream::iter([Err(failed())])).boxed(),
                }
            },
            output: Box::pin(self.out.clone()),
            errors: Box::pin(self.err.clone()),
        })
    }

    fn raw(&self) -> io::Result<Box<dyn Any + Send>> {
        Ok(Box::new(()))
    }
}

#[derive(Clone, Default)]
pub(crate) struct Written(Arc<Mutex<Vec<u8>>>);

impl Written {
    pub(crate) fn text(&self) -> String {
        let written = self.0.lock().expect("no writer panics");
        let text = String::from_utf8_lossy(&written);
        anstream::adapter::strip_str(&text).to_string()
    }
}

impl Write for Written {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("no writer panics").write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl AsyncWrite for Written {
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
