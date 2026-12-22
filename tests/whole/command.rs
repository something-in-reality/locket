//! The command as a person types it: the one place that calls it.

use std::any::Any;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cli::{Arguments, Attached, Ran, Simulated, Verb};
use simulation::Hosts;
use zeroize::Zeroizing;

use crate::files::ALICE;

/// The machines that a person types the command at.
#[derive(Clone)]
pub(crate) struct Command {
    /// The simulation's hosts.
    pub(crate) hosts: Arc<Hosts>,
    /// The locket's key file.
    pub(crate) key: PathBuf,
    /// The locket's directory.
    pub(crate) files: PathBuf,
}

impl Command {
    /// Deploys the files from `host`.
    pub(crate) async fn deploy(&self, host: &str) -> Ran {
        self.run(ALICE, host, &["deploy", "--yes"], "").await
    }

    /// Deploys the files from `host` without a terminal at which to ask.
    pub(crate) async fn deploy_unasked(&self, host: &str) -> Ran {
        self.run(ALICE, host, &["deploy"], "").await
    }

    /// Deploys the files from `host` at a terminal, where `answer` is typed to what the command asks.
    /// Returns whether it ended as it should, and what it printed.
    pub(crate) async fn deploy_answered(&self, host: &str, answer: &str) -> (bool, String) {
        let terminal = Typed {
            answer: answer.to_owned(),
            shown: Shown::default(),
        };
        let shown = terminal.shown.clone();
        let machine = self.at(ALICE, host).machine(Arc::new(terminal));
        let arguments = Arguments {
            directory: Some(self.files.clone()),
            verb: Verb::Deploy { yes: false },
        };
        let ended = cli::run(arguments, &machine).await;
        (matches!(ended, Ok(cli::Exit::Converged)), shown.text())
    }

    /// Runs `program` on `to` by the locket's key, which the machine `from` has.
    pub(crate) async fn recover(&self, from: &str, to: &str, program: &str) -> Ran {
        self.run(ALICE, from, &["run", "--recover", to, program], "")
            .await
    }

    /// Prints what a deploy from `host` would change.
    pub(crate) async fn diff(&self, host: &str) -> Ran {
        self.run(ALICE, host, &["diff"], "").await
    }

    /// Runs `program` on `to` as `user`, who sits at `from`.
    pub(crate) async fn login(&self, user: &str, from: &str, to: &str, program: &str) -> Ran {
        let words = ["run", to].into_iter().chain(program.split(' '));
        self.run(user, from, &words.collect::<Vec<_>>(), "").await
    }

    /// Returns everything that `locket log` prints at `host`.
    pub(crate) async fn log(&self, host: &str) -> Ran {
        self.run(ALICE, host, &["log"], "").await
    }

    /// Seals `value` as the file `path` of the files.
    pub(crate) async fn seal(&self, host: &str, path: &str, value: &str) -> Ran {
        self.run(ALICE, host, &["seal", path], value).await
    }

    /// Writes what `host` needs to start with nobody to ask to `directory`.
    pub(crate) async fn credential(&self, host: &str, directory: &Path) -> Ran {
        let directory = directory.to_str().expect("a path of text");
        let words = ["key", "credential", host, directory];
        self.run(ALICE, host, &words, "").await
    }

    /// Runs `locket` with `arguments` at `host`, as `user`, with `input` as its standard input.
    async fn run(&self, user: &str, host: &str, arguments: &[&str], input: &str) -> Ran {
        let on = self.at(user, host);
        let ran = on.run(&self.files, arguments, input.as_bytes()).await;
        ran.expect("the machine has a store")
    }

    /// Returns `host`, as `user` sits at it.
    fn at(&self, user: &str, host: &str) -> Simulated {
        Simulated {
            hosts: Arc::clone(&self.hosts),
            host: host.parse().expect("a host's name"),
            user: user.parse().expect("a user's name"),
            key: self.key.clone(),
        }
    }
}

/// A terminal at which a person types `answer` to whatever is asked.
struct Typed {
    answer: String,
    shown: Shown,
}

/// What a terminal shows.
#[derive(Clone, Default)]
struct Shown(Arc<Mutex<Vec<u8>>>);

impl Shown {
    fn text(&self) -> String {
        let shown = self.0.lock().expect("no writer panics");
        String::from_utf8_lossy(&shown).into_owned()
    }
}

impl Write for Shown {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("no writer panics").extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl cli::Terminal for Typed {
    fn out(&self) -> Box<dyn Write + Send> {
        Box::new(self.shown.clone())
    }

    fn err(&self) -> Box<dyn Write + Send> {
        Box::new(self.shown.clone())
    }

    fn line(&self, prompt: &str, _echo: bool) -> io::Result<Option<Zeroizing<String>>> {
        writeln!(self.shown.clone(), "{prompt}{}", self.answer)?;
        Ok(Some(Zeroizing::new(self.answer.clone())))
    }

    fn input(&self) -> io::Result<Zeroizing<Vec<u8>>> {
        Ok(Zeroizing::default())
    }

    fn is_terminal(&self) -> bool {
        true
    }

    fn attach(&self) -> io::Result<Attached> {
        Err(io::Error::other("no program runs at this terminal"))
    }

    fn raw(&self) -> io::Result<Box<dyn Any + Send>> {
        Ok(Box::new(()))
    }
}
