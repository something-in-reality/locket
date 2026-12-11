//! [`Machine`]: the machine the command runs on, everything outside its process; and its
//! [`Terminal`], the one part of it a person acts through.

use std::collections::BTreeMap;
use std::io::{self, BufRead as _, IsTerminal as _, Read as _, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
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

/// Returns the builder of the operator's kernel of the locket named, whose key is the seed given,
/// running the components given, in the directories given, its endpoint bound on the locket's
/// relay where it states one.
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

/// The machine the command runs on: everything outside its process. [`Machine::this`] is the one
/// this process runs on; a test states each part.
#[derive(Clone)]
pub struct Machine {
    /// Its name: the first label of its node name, in lower case.
    pub name: String,
    /// Nix's system of it: `aarch64-darwin`.
    pub system: String,
    /// The directory the command runs in.
    pub working: PathBuf,
    /// The key's file.
    pub key: PathBuf,
    /// The user a shell is opened as where the target names none.
    pub user: Option<String>,
    /// Runs its programs: `nix`, `nix-store`, `sudo`.
    pub proc: Arc<dyn Proc>,
    /// The directories of the operator's kernels: a path a grant names is under `root`, and each
    /// locket's state is `state/<locket>`.
    pub directories: Directories,
    /// The release the command is installed with.
    pub release: Release,
    /// Makes the operator's kernel: its endpoint, wall clock, seed and internet.
    pub kernels: Kernels,
    /// The terminal a person runs the command at.
    pub terminal: Arc<dyn Terminal>,
}

/// The terminal a person runs the command at: its standard output, error and input.
pub trait Terminal: Send + Sync {
    /// Returns a writer of standard output, which shows what a command shows.
    fn out(&self) -> Box<dyn Write + Send>;
    /// Returns a writer of standard error, which shows notes and questions.
    fn err(&self) -> Box<dyn Write + Send>;
    /// Returns the line typed after `prompt`, without its newline, shown as it is typed where
    /// `echo`; `None` where standard input is no terminal.
    ///
    /// # Errors
    ///
    /// Returns the error of reading standard input or writing the prompt.
    fn line(&self, prompt: &str, echo: bool) -> io::Result<Option<Zeroizing<String>>>;
    /// Returns standard input to its end.
    ///
    /// # Errors
    ///
    /// Returns the error of reading standard input.
    fn input(&self) -> io::Result<Zeroizing<Vec<u8>>>;
    /// Returns whether standard output is a terminal.
    fn is_terminal(&self) -> bool;
}

impl Machine {
    /// Returns the machine this process runs on: its node name and system, the working
    /// directory, `$LOCKET_KEY_FILE` or `~/.config/locket/key`, `$USER`, `$XDG_STATE_HOME` or
    /// `~/.local/state`, the release `LOCKET_COMPONENTS` and `LOCKET_FLAKE` name, the system's
    /// programs, a kernel on iroh, and standard input, output and error.
    ///
    /// # Errors
    ///
    /// Returns an error where the working directory does not read, no home directory is known
    /// for the key or the kernels' state, or `LOCKET_COMPONENTS` is not set.
    pub fn this() -> Result<Machine> {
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
        Ok(Machine {
            name: name.to_ascii_lowercase(),
            system: format!("{}-{os}", std::env::consts::ARCH),
            working: std::env::current_dir().context("failed to read the working directory")?,
            key: key()?,
            user: std::env::var("USER").ok(),
            proc: Arc::new(kernel::SystemProc),
            directories: Directories {
                root: "/".into(),
                state: state()?,
            },
            release: release()?,
            kernels,
            terminal: Arc::new(Stdio),
        })
    }

    /// Returns nix, as the machine runs it.
    pub(crate) fn nix(&self) -> Nix<'_> {
        Nix {
            proc: &*self.proc,
            root: &self.directories.root,
        }
    }

    /// Returns the line the terminal reads after `prompt`, as [`Terminal::line`], read off the
    /// runtime's threads.
    ///
    /// # Errors
    ///
    /// Returns the error of reading it.
    pub(crate) async fn line(&self, prompt: String, echo: bool) -> Result<Option<Zeroizing<String>>> {
        let terminal = Arc::clone(&self.terminal);
        let read = tokio::task::spawn_blocking(move || terminal.line(&prompt, echo));
        Ok(read.await??)
    }

    /// Returns standard input to its end, as [`Terminal::input`], read off the runtime's threads.
    ///
    /// # Errors
    ///
    /// Returns the error of reading it.
    pub(crate) async fn input(&self) -> Result<Zeroizing<Vec<u8>>> {
        let terminal = Arc::clone(&self.terminal);
        Ok(tokio::task::spawn_blocking(move || terminal.input()).await??)
    }

    /// Returns this machine's host file, which its system installs at
    /// [`HostFile::PATH`] under the kernel's root; `None` where the machine is no host.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Manifest`] where the host file does not parse, and an error where it
    /// does not read.
    pub(crate) fn host_file(&self) -> Result<Option<HostFile>> {
        let relative = Path::new(HostFile::PATH)
            .strip_prefix("/")
            .expect("the host file's path is absolute");
        let path = self.directories.root.join(relative);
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
            .field("directories", &self.directories)
            .field("release", &self.release)
            .finish_non_exhaustive()
    }
}

/// Returns the path of the key's file: `$LOCKET_KEY_FILE`, or `~/.config/locket/key`.
fn key() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("LOCKET_KEY_FILE") {
        return Ok(path.into());
    }
    let home = std::env::home_dir().context("no home directory, and no `$LOCKET_KEY_FILE`")?;
    Ok(home.join(".config/locket/key"))
}

/// Returns the directory of the operator's kernels' state: `locket` in `$XDG_STATE_HOME`, or in
/// `~/.local/state`.
fn state() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/state")))
        .ok_or_else(|| anyhow!("no home directory for the kernel's state"))?;
    Ok(base.join("locket"))
}

/// Returns the release this build of `locket` is installed with: the components of the
/// directory `LOCKET_COMPONENTS` names, and the flake `LOCKET_FLAKE` names, each as built or else
/// as set.
fn release() -> Result<Release> {
    let components = option_env!("LOCKET_COMPONENTS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCKET_COMPONENTS").map(PathBuf::from))
        .context("no release: `LOCKET_COMPONENTS` is not set")?;
    let flake = option_env!("LOCKET_FLAKE")
        .map(str::to_owned)
        .or_else(|| std::env::var("LOCKET_FLAKE").ok());
    Ok(Release { components, flake })
}

/// The process's standard input, output and error. Output and error are written in colour where
/// each is a terminal; a line typed without echo is read as `rpassword` reads it.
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
