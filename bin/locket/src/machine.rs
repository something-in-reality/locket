use std::any::Any;
use std::io::{self, BufRead as _, IsTerminal as _, Read as _, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Context as _, Result};
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _, TryStreamExt as _};
use identity::{RelayUrl, SecretKey};
use manifest::HostFile;
use net::local::Duplex;
use rustix::termios::{self, OptionalActions, Termios};
use schema::declaration;
use schema::programs::{Input, Screen, Size};
use seal::{Recipients, Seal};
use tokio::io::AsyncWrite;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::io::ReaderStream;
use unsafe_::{Proc, SystemProc};
use zeroize::Zeroizing;

use crate::Refusal;
use crate::locketd::Locketd;
use crate::nix::Nix;

/// How the command reaches kernels: this machine's own, and, to recover a host, that host's.
pub trait Kernels: Send + Sync {
    /// Connects to the machine's own kernel, as the user who runs the command.
    fn local(&self) -> BoxFuture<'_, io::Result<Box<dyn Duplex>>>;

    /// Binds an endpoint with the key `key`, on the locket's relay if it has one.
    fn endpoint(
        &self,
        key: SecretKey,
        relay: Option<RelayUrl>,
    ) -> BoxFuture<'_, net::Result<net::Endpoint>>;
}

#[derive(Clone)]
pub struct Machine {
    pub working: PathBuf,
    pub key: Result<PathBuf, Unset>,
    pub proc: Arc<dyn Proc>,
    /// What the machine's paths are under.
    pub root: PathBuf,
    /// The format of the declarations that this release of locket makes ([`format()`](declaration::format)).
    pub format: Result<u32, Unset>,
    pub kernels: Arc<dyn Kernels>,
    pub seal: Seal,
    pub terminal: Arc<dyn Terminal>,
    /// When the command began.
    pub now: SystemTime,
}

pub type Writer = Pin<Box<dyn AsyncWrite + Send>>;

pub struct Attached {
    /// `None` unless both standard input and output are a terminal.
    pub screen: Option<Screen>,
    /// What is typed, or read of standard input, and each size that the terminal takes from now on.
    pub input: BoxStream<'static, schema::Result<Input>>,
    pub output: Writer,
    pub errors: Writer,
}

impl std::fmt::Debug for Attached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attached")
            .field("screen", &self.screen)
            .finish_non_exhaustive()
    }
}

pub trait Terminal: Send + Sync {
    fn out(&self) -> Box<dyn Write + Send>;
    fn err(&self) -> Box<dyn Write + Send>;
    /// Returns the line typed after `prompt`, without the newline.
    fn line(&self, prompt: &str, echo: bool) -> io::Result<Option<Zeroizing<String>>>;
    fn input(&self) -> io::Result<Zeroizing<Vec<u8>>>;
    fn is_terminal(&self) -> bool;
    fn attach(&self) -> io::Result<Attached>;
    /// Makes the terminal pass on each key as it is typed, until the value returned is dropped.
    fn raw(&self) -> io::Result<Box<dyn Any + Send>>;
}

/// A part of the machine that the environment does not say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unset {
    #[error("cannot locate the key: `$LOCKET_KEY_FILE` is not set and there is no home directory")]
    Key,
    #[error("`LOCKET_COMPONENTS` is not set")]
    Release,
}

impl Machine {
    /// Returns the machine that this process runs on.
    #[must_use]
    pub fn this() -> Machine {
        Machine {
            working: PathBuf::from("."),
            key: key(),
            proc: Arc::new(SystemProc),
            root: PathBuf::from("/"),
            format: format(),
            kernels: Arc::new(Live),
            seal: Recipients::seal,
            terminal: Arc::new(Stdio),
            now: SystemTime::now(),
        }
    }

    pub(crate) fn locketd(&self) -> Locketd {
        Locketd::new(Arc::clone(&self.kernels))
    }

    pub(crate) fn nix(&self) -> Nix<'_> {
        Nix { machine: self }
    }

    pub(crate) fn path(&self, path: &Path) -> PathBuf {
        self.root.join(path.strip_prefix("/").unwrap_or(path))
    }

    /// Reads outside the runtime, so that an interrupt ends the command at once.
    pub(crate) async fn line(
        &self,
        prompt: String,
        echo: bool,
    ) -> Result<Option<Zeroizing<String>>> {
        let terminal = Arc::clone(&self.terminal);
        let read = tokio::task::spawn_blocking(move || terminal.line(&prompt, echo));
        Ok(read.await??)
    }

    pub(crate) async fn input(&self) -> Result<Zeroizing<Vec<u8>>> {
        let terminal = Arc::clone(&self.terminal);
        Ok(tokio::task::spawn_blocking(move || terminal.input()).await??)
    }

    pub(crate) fn host_file(&self) -> Result<Option<HostFile>> {
        let path = self.path(Path::new(HostFile::PATH));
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
            .field("working", &self.working)
            .field("key", &self.key)
            .field("root", &self.root)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

fn key() -> Result<PathBuf, Unset> {
    if let Some(path) = std::env::var_os("LOCKET_KEY_FILE") {
        return Ok(path.into());
    }
    let home = std::env::home_dir().ok_or(Unset::Key)?;
    Ok(home.join(".config/locket/key"))
}

/// Of the release that `LOCKET_COMPONENTS` of the build environment names, or else of the runtime's.
fn format() -> Result<u32, Unset> {
    let components = option_env!("LOCKET_COMPONENTS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCKET_COMPONENTS").map(PathBuf::from))
        .ok_or(Unset::Release)?;
    Ok(declaration::format(&components))
}

struct Live;

impl Kernels for Live {
    fn local(&self) -> BoxFuture<'_, io::Result<Box<dyn Duplex>>> {
        async {
            let socket = tokio::net::UnixStream::connect(net::local::SOCKET).await?;
            Ok(Box::new(socket) as Box<dyn Duplex>)
        }
        .boxed()
    }

    fn endpoint(
        &self,
        key: SecretKey,
        relay: Option<RelayUrl>,
    ) -> BoxFuture<'_, net::Result<net::Endpoint>> {
        net::Endpoint::bind(key, relay, None).boxed()
    }
}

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

    fn attach(&self) -> io::Result<Attached> {
        let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
        let screen = terminal.then(|| {
            let kind = std::env::var("TERM").unwrap_or_else(|_| "dumb".to_owned());
            size().map(|size| Screen { kind, size })
        });
        let sizes = if terminal {
            let changes = signal(SignalKind::window_change())?;
            let sizes = stream::unfold(changes, |mut changes| async move {
                changes.recv().await?;
                Some((size().ok(), changes))
            });
            let sizes = sizes.filter_map(std::future::ready);
            sizes.map(|size| Ok(Input::Resize(size))).boxed()
        } else {
            stream::empty().boxed()
        };
        let typed = ReaderStream::new(tokio::io::stdin());
        let typed = typed.map_ok(|bytes| Input::Bytes(bytes.into()));
        let typed = typed.map_err(|error| schema::Error::Reject(error.to_string()));
        Ok(Attached {
            screen: screen.transpose()?,
            input: stream::select(typed, sizes).boxed(),
            output: Box::pin(tokio::io::stdout()),
            errors: Box::pin(tokio::io::stderr()),
        })
    }

    fn raw(&self) -> io::Result<Box<dyn Any + Send>> {
        let cooked = termios::tcgetattr(io::stdin())?;
        let mut raw = cooked.clone();
        raw.make_raw();
        let restored = Cooked(cooked);
        termios::tcsetattr(io::stdin(), OptionalActions::Now, &raw)?;
        Ok(Box::new(restored))
    }
}

fn size() -> io::Result<Size> {
    let size = termios::tcgetwinsize(io::stdout())?;
    Ok(Size {
        columns: size.ws_col,
        rows: size.ws_row,
    })
}

/// The mode of the terminal, which it takes again once this is dropped.
struct Cooked(Termios);

impl Drop for Cooked {
    fn drop(&mut self) {
        // The terminal may be gone, and then has no mode.
        let _ = termios::tcsetattr(io::stdin(), OptionalActions::Drain, &self.0);
    }
}
