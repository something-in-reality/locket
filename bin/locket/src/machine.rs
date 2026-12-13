//! [`Machine`], the machine the command runs on (everything outside the process), and its
//! [`Terminal`], the part of the machine a person interacts with.

use std::collections::BTreeMap;
use std::io::{self, BufRead as _, IsTerminal as _, Read as _, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use identity::{Locket, RelayUrl, Seed};
use kernel::{Directories, Kernel, Proc};
use manifest::HostFile;
use schema::Name;
use schema::declaration::Component;
use zeroize::Zeroizing;

use crate::Release;
use crate::deploy::Refusal;
use crate::nix::Nix;

/// Returns the builder of the operator's kernel for the named locket, with the given seed as its
/// key, running the given components in the given directories. The kernel's endpoint is bound
/// on the locket's relay if the locket configures one.
pub type Kernels = Arc<
    dyn Fn(
            Name,
            Seed<Locket>,
            Option<RelayUrl>,
            BTreeMap<Name, Component>,
            Directories,
        ) -> BoxFuture<'static, Result<kernel::Builder>>
        + Send
        + Sync,
>;

/// The machine the command runs on: everything outside the process. [`Machine::this`] returns
/// the machine this process runs on; a test sets each field itself.
#[derive(Clone)]
pub struct Machine {
    /// The machine's name: the first label of its node name, in lower case.
    pub name: String,
    /// The machine's nix system, such as `aarch64-darwin`.
    pub system: String,
    /// The directory the command runs in.
    pub working: PathBuf,
    /// The path of the key file.
    pub key: Result<PathBuf, Unset>,
    /// The user a shell is opened as if the target names no user.
    pub user: Result<String, Unset>,
    /// Runs the machine's programs, such as `nix`, `nix-store` and `sudo`.
    pub proc: Arc<dyn Proc>,
    /// The directory that the machine's paths are under: paths named by grants, store paths
    /// printed by nix, and the host file.
    pub root: PathBuf,
    /// The state directory of the operator's kernels; each locket's state is in
    /// `<state>/<locket>`.
    pub state: Result<PathBuf, Unset>,
    /// The release the command is installed with.
    pub release: Result<Release, Unset>,
    /// Creates the operator's kernel, which provides its endpoint, wall clock, seed and internet.
    pub kernels: Kernels,
    /// The terminal a person runs the command from.
    pub terminal: Arc<dyn Terminal>,
}

/// The terminal a person runs the command from: its standard output, error and input.
pub trait Terminal: Send + Sync {
    /// Returns a writer for standard output, where the command prints its output.
    fn out(&self) -> Box<dyn Write + Send>;
    /// Returns a writer for standard error, where notes and prompts are printed.
    fn err(&self) -> Box<dyn Write + Send>;
    /// Returns the line typed after `prompt`, without the newline, echoing it as it is typed if
    /// `echo` is true. Returns `None` if standard input is not a terminal.
    ///
    /// # Errors
    ///
    /// Returns an error if reading standard input or writing the prompt fails.
    fn line(&self, prompt: &str, echo: bool) -> io::Result<Option<Zeroizing<String>>>;
    /// Reads standard input to the end and returns it.
    ///
    /// # Errors
    ///
    /// Returns an error if reading standard input fails.
    fn input(&self) -> io::Result<Zeroizing<Vec<u8>>>;
    /// Returns whether standard output is a terminal.
    fn is_terminal(&self) -> bool;
}

/// A part of the machine that the environment does not configure. A command that needs it
/// returns this error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unset {
    /// Neither `$LOCKET_KEY_FILE` nor the home directory is known.
    #[error("cannot locate the key: `$LOCKET_KEY_FILE` is not set and there is no home directory")]
    Key,
    /// `$USER` is not set.
    #[error("no user given and `$USER` is not set")]
    User,
    /// Neither `$XDG_STATE_HOME` nor the home directory is known.
    #[error(
        "cannot locate the state directory: `$XDG_STATE_HOME` is not set and there is no home directory"
    )]
    State,
    /// `LOCKET_COMPONENTS` is not set.
    #[error("`LOCKET_COMPONENTS` is not set")]
    Release,
}

impl Machine {
    /// Returns the machine this process runs on: its node name and system, the working
    /// directory, `$LOCKET_KEY_FILE` or `~/.config/locket/key`, `$USER`, `/`, `$XDG_STATE_HOME`
    /// or `~/.local/state`, the release named by `LOCKET_COMPONENTS`, the system's programs, a
    /// kernel on iroh, and standard input, output and error. A part that the environment does not
    /// configure is [`Unset`].
    #[must_use]
    pub fn this() -> Machine {
        let uname = rustix::system::uname();
        let nodename = uname.nodename().to_string_lossy();
        let name = nodename.split('.').next().unwrap_or_default();
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            os => os,
        };
        let kernels: Kernels = Arc::new(|name, seed, relay, components, directories| {
            async move {
                let endpoint = net::Endpoint::builder(seed.endpoint_key())
                    .relay(relay)
                    .alpns(kernel::ALPNS)
                    .bind()
                    .await?;
                Ok(Kernel::operator(
                    name,
                    seed,
                    components,
                    endpoint,
                    directories,
                ))
            }
            .boxed()
        });
        Machine {
            name: name.to_ascii_lowercase(),
            system: format!("{}-{os}", std::env::consts::ARCH),
            working: PathBuf::from("."),
            key: key(),
            user: std::env::var("USER").map_err(|_| Unset::User),
            proc: Arc::new(kernel::SystemProc),
            root: PathBuf::from("/"),
            state: state(),
            release: release(),
            kernels,
            terminal: Arc::new(Stdio),
        }
    }

    /// Returns nix, run through the machine's programs.
    pub(crate) fn nix(&self) -> Nix<'_> {
        Nix {
            proc: &*self.proc,
            root: &self.root,
        }
    }

    /// Returns the line read from the terminal after `prompt`, as [`Terminal::line`] does,
    /// reading on a blocking thread outside the runtime.
    ///
    /// # Errors
    ///
    /// Returns an error if reading the line fails.
    pub(crate) async fn line(
        &self,
        prompt: String,
        echo: bool,
    ) -> Result<Option<Zeroizing<String>>> {
        let terminal = Arc::clone(&self.terminal);
        let read = tokio::task::spawn_blocking(move || terminal.line(&prompt, echo));
        Ok(read.await??)
    }

    /// Reads standard input to the end, as [`Terminal::input`] does, on a blocking thread outside
    /// the runtime.
    ///
    /// # Errors
    ///
    /// Returns an error if reading standard input fails.
    pub(crate) async fn input(&self) -> Result<Zeroizing<Vec<u8>>> {
        let terminal = Arc::clone(&self.terminal);
        Ok(tokio::task::spawn_blocking(move || terminal.input()).await??)
    }

    /// Returns this machine's host file, which the machine's system installs at
    /// [`HostFile::PATH`] under the kernel's root. Returns `None` if the machine is not a host.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Manifest`] if the host file does not parse, and an error if it cannot
    /// be read.
    pub(crate) fn host_file(&self) -> Result<Option<HostFile>> {
        let relative = Path::new(HostFile::PATH)
            .strip_prefix("/")
            .expect("the host file's path is absolute");
        let path = self.root.join(relative);
        let text = match std::fs::read_to_string(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            read => read.with_context(|| format!("failed to read `{}`", path.display()))?,
        };
        Ok(Some(text.parse().map_err(Refusal::Manifest)?))
    }
}

impl std::fmt::Debug for Machine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Machine")
            .field("name", &self.name)
            .field("system", &self.system)
            .field("working", &self.working)
            .field("key", &self.key)
            .field("user", &self.user)
            .field("root", &self.root)
            .field("state", &self.state)
            .field("release", &self.release)
            .finish_non_exhaustive()
    }
}

/// Returns the path of the key file: `$LOCKET_KEY_FILE`, or `~/.config/locket/key`.
fn key() -> Result<PathBuf, Unset> {
    if let Some(path) = std::env::var_os("LOCKET_KEY_FILE") {
        return Ok(path.into());
    }
    let home = std::env::home_dir().ok_or(Unset::Key)?;
    Ok(home.join(".config/locket/key"))
}

/// Returns the state directory of the operator's kernels: `locket` in `$XDG_STATE_HOME`, or in
/// `~/.local/state`.
fn state() -> Result<PathBuf, Unset> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/state")))
        .ok_or(Unset::State)?;
    Ok(base.join("locket"))
}

/// Returns the release this build of `locket` is installed with: the components in the directory
/// named by `LOCKET_COMPONENTS`, taken from the build environment, otherwise from the runtime
/// environment.
fn release() -> Result<Release, Unset> {
    let components = option_env!("LOCKET_COMPONENTS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCKET_COMPONENTS").map(PathBuf::from))
        .ok_or(Unset::Release)?;
    Ok(Release { components })
}

/// The process's standard input, output and error. Output and error are written in colour if
/// each is a terminal; a line typed without echo is read with `rpassword`.
struct Stdio;

impl Terminal for Stdio {
    fn out(&self) -> Box<dyn Write + Send> {
        Box::new(anstream::stdout())
    }

    fn err(&self) -> Box<dyn Write + Send> {
        Box::new(anstream::stderr())
    }

    fn line(&self, prompt: &str, echo: bool) -> io::Result<Option<Zeroizing<String>>> {
        let stdin = io::stdin();
        if !stdin.is_terminal() {
            return Ok(None);
        }
        if !echo {
            return rpassword::prompt_password(prompt).map(|line| Some(Zeroizing::new(line)));
        }
        let mut err = anstream::stderr();
        write!(err, "{prompt}")?;
        err.flush()?;
        let mut line = Zeroizing::new(String::new());
        stdin.lock().read_line(&mut line)?;
        let typed = line.trim_end_matches(['\n', '\r']).len();
        line.truncate(typed);
        Ok(Some(line))
    }

    fn input(&self) -> io::Result<Zeroizing<Vec<u8>>> {
        let mut input = Zeroizing::new(Vec::new());
        io::stdin().read_to_end(&mut input)?;
        Ok(input)
    }

    fn is_terminal(&self) -> bool {
        io::stdout().is_terminal()
    }
}
