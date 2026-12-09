//! The `locket` command: the kernel of the host it runs on, with a person in front of it; and with
//! `locket kernel`, a host's kernel as a service.
//!
//! A command of a locket runs in its directory, the current one or `-C`. A failure prints
//! `error:` and its chain on one line. The command exits 0 converged, 1 failed, 2 usage, 75
//! unfinished and 130 interrupted.

use std::io::{IsTerminal as _, Read as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use anstyle::{AnsiColor, Style};
use anyhow::{Context as _, Result, anyhow};
use clap::{Args, Parser, Subcommand};
use futures::FutureExt as _;
use identity::{Credential, Host};
use kernel::proc::System;
use kernel::wire::Iroh;
use kernel::{Directories, Kernel};
use locket_cli::files::{self, Files};
use locket_cli::{Command, Exit, Machine, Options, Release, host, key, new, update};
use schema::deploy::SecretFile;
use schema::{Name, Report, native};
use tokio::signal::unix::{SignalKind, signal};

/// The style of the label `error:`.
const ERROR: Style = AnsiColor::Red.on_default().bold();

/// Runs your machines and accounts.
#[derive(Debug, Parser)]
#[command(name = "locket", version = identity::VERSION)]
struct Arguments {
    #[command(subcommand)]
    command: Verb,
}

/// A command.
#[derive(Debug, Subcommand)]
enum Verb {
    /// Runs a host's kernel until a signal.
    Kernel {
        /// The host's credential.
        #[arg(long)]
        credential: PathBuf,
        /// The directory of each component's state and the kernel's own.
        #[arg(long)]
        state: PathBuf,
    },
    /// Deploys the locket's files, and follows each host to the declaration.
    Deploy {
        #[command(flatten)]
        locket: Locket,
        /// Consents to the changes without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Shows what `deploy` would change, and changes nothing.
    Diff {
        #[command(flatten)]
        locket: Locket,
    },
    /// Shows what each host runs.
    Status {
        #[command(flatten)]
        locket: Locket,
    },
    /// Shows the lines the components wrote to standard error.
    Logs {
        #[command(flatten)]
        locket: Locket,
        /// Only the lines of this host.
        host: Option<String>,
        /// Only the lines of this component.
        component: Option<String>,
    },
    /// Opens a shell on a host, or runs a command there.
    Ssh {
        #[command(flatten)]
        locket: Locket,
        /// The host, as `[USER@]HOST`; the user is `root` where unnamed.
        target: String,
        /// The command and its arguments.
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Seals a secret at its path in the locket's directory: typed at the terminal without echo,
    /// or else standard input to its end; or, with `--from`, the file sealed at another path.
    Seal {
        #[command(flatten)]
        locket: Locket,
        /// The secret's path, ending in `.secret`: a module's
        /// `modules/<module>/<part>/secrets/<name>.secret`, a user's
        /// `users/<user>/secrets/<name>.secret`, or a component's
        /// `secrets/<component>/<name>.secret`.
        path: SecretFile,
        /// Seals the file sealed at OLD, a path in the locket's directory, as PATH, and removes
        /// OLD.
        #[arg(long, value_name = "OLD")]
        from: Option<PathBuf>,
    },
    /// Makes the key, prints it as words or restores it from them.
    Key {
        #[command(subcommand)]
        command: KeyVerb,
    },
    /// Writes something new.
    New {
        #[command(subcommand)]
        command: NewVerb,
    },
    /// Locks the locket's flake again: every input, or those named.
    Update {
        #[command(flatten)]
        locket: Locket,
        /// The inputs.
        inputs: Vec<String>,
    },
}

/// The locket a command is of.
#[derive(Debug, Args)]
struct Locket {
    /// The locket's directory.
    #[arg(short = 'C', default_value = ".")]
    directory: PathBuf,
}

/// A command of the key.
#[derive(Debug, Subcommand)]
enum KeyVerb {
    /// Makes a new key, where none is.
    New,
    /// Prints the key's 24 words at the terminal.
    Export,
    /// Writes the key, where none is, from its 24 words typed at the terminal.
    Import,
    /// Writes a host's credential to a new file, for a machine no provider makes.
    Credential {
        #[command(flatten)]
        locket: Locket,
        /// The host, as `locket.toml` names it.
        host: Name,
        /// The file to write.
        path: PathBuf,
    },
}

/// A command that writes something new.
#[derive(Debug, Subcommand)]
enum NewVerb {
    /// Writes an app in a new directory of its name.
    App {
        /// The app's name.
        name: Name,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Arguments::parse().command).await {
        Ok(exit) => exit.into(),
        Err(error) => {
            let error: &(dyn std::error::Error + 'static) = error.as_ref();
            anstream::eprintln!("{ERROR}error:{ERROR:#} {}", Report::new(error));
            Exit::Failed.into()
        }
    }
}

/// Runs `verb`.
async fn run(verb: Verb) -> Result<Exit> {
    let mut out = anstream::stdout();
    match verb {
        Verb::Kernel { credential, state } => {
            let release = release()?;
            kernel(&credential, state, &release.components)
                .await
                .map(|()| Exit::Converged)
        }
        Verb::Deploy { locket, yes } => {
            let deploy = command(&locket)?.deploy(Options { diff: false, yes }, &mut out);
            interruptible(deploy).await
        }
        Verb::Diff { locket } => {
            command(&locket)?
                .deploy(
                    Options {
                        diff: true,
                        yes: false,
                    },
                    &mut out,
                )
                .await
        }
        Verb::Status { locket } => command(&locket)?.status(&mut out).await,
        Verb::Logs {
            locket,
            host,
            component,
        } => {
            command(&locket)?
                .logs(host.as_deref(), component.as_deref(), &mut out)
                .await
        }
        Verb::Ssh {
            locket,
            target,
            command: argv,
        } => {
            let (user, host) = target.split_once('@').unwrap_or(("root", &target));
            let code = command(&locket)?.ssh(host, user, &argv).await?;
            std::process::exit(code.into());
        }
        Verb::Seal { locket, path, from } => {
            let files = Files::read(&directory(&locket)?)?;
            let root = key::read()?;
            match from {
                Some(from) => {
                    files::moved(&root, &files, &from, &path)?;
                    anstream::eprintln!("sealed `{path}` from `{}`", from.display());
                }
                None => {
                    let value = read_secret(&format!("secret for {path}: "))?;
                    files::seal(&root, &files, &path, &value)?;
                    anstream::eprintln!("sealed `{path}`");
                }
            }
            Ok(Exit::Converged)
        }
        Verb::Key {
            command: KeyVerb::New,
        } => key::new().map(|()| Exit::Converged),
        Verb::Key {
            command: KeyVerb::Export,
        } => key::export().map(|()| Exit::Converged),
        Verb::Key {
            command: KeyVerb::Import,
        } => key::import().map(|()| Exit::Converged),
        Verb::Key {
            command: KeyVerb::Credential { locket, host, path },
        } => {
            let files = Files::read(&directory(&locket)?)?;
            key::credential(&key::read()?, &files, &host, &path)?;
            anstream::eprintln!("wrote the credential of `{host}` to {}", path.display());
            Ok(Exit::Converged)
        }
        Verb::New {
            command: NewVerb::App { name },
        } => {
            new::app(Path::new("."), &name, &release()?)?;
            anstream::eprintln!("wrote the app `{name}` in {name}/");
            Ok(Exit::Converged)
        }
        Verb::Update { locket, inputs } => update::run(&directory(&locket)?, &inputs, &mut out)
            .await
            .map(|()| Exit::Converged),
    }
}

/// Returns what `future` returns, or [`Exit::Interrupted`] once an interrupt arrives first.
async fn interruptible(future: impl Future<Output = Result<Exit>>) -> Result<Exit> {
    tokio::select! {
        exit = future => exit,
        interrupted = tokio::signal::ctrl_c() => {
            interrupted.context("failed to watch for an interrupt")?;
            Ok(Exit::Interrupted)
        }
    }
}

/// Returns the locket's directory, absolute.
fn directory(locket: &Locket) -> Result<PathBuf> {
    std::fs::canonicalize(&locket.directory)
        .with_context(|| format!("failed to resolve `{}`", locket.directory.display()))
}

/// Returns the release this build of `locket` is installed with: the directories
/// `LOCKET_COMPONENTS` and `LOCKET_IMAGES` name, as built or else as set.
fn release() -> Result<Release> {
    let named = |built: Option<&'static str>, variable: &str| -> Result<PathBuf> {
        built
            .map(PathBuf::from)
            .or_else(|| std::env::var_os(variable).map(PathBuf::from))
            .with_context(|| format!("no release: `{variable}` is not set"))
    };
    Ok(Release {
        components: named(option_env!("LOCKET_COMPONENTS"), "LOCKET_COMPONENTS")?,
        images: named(option_env!("LOCKET_IMAGES"), "LOCKET_IMAGES")?,
    })
}

/// Returns the command of the locket `locket` on this machine: its kernel's state in the user's
/// state directory, its root the machine's, and its wire iroh.
fn command(locket: &Locket) -> Result<Command> {
    let state = state()?;
    let machine = Machine {
        room: blob::Room::Disk(state.join(native::BLOB)),
        directories: Directories {
            root: "/".into(),
            state,
        },
        proc: Arc::new(System),
        kernel: Box::new(|credential: Credential<Host>, directories: Directories| {
            async move {
                let wire = Iroh::bind(&credential)
                    .await
                    .map_err(std::io::Error::other)?;
                Ok(Kernel::host(credential, wire, directories))
            }
            .boxed()
        }),
    };
    Ok(Command {
        root: key::read()?,
        directory: directory(locket)?,
        release: release()?,
        machine,
    })
}

/// Returns the directory of the command's kernel's state: `locket` in `$XDG_STATE_HOME`, or in
/// `~/.local/state`.
fn state() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/state")))
        .ok_or_else(|| anyhow!("no home directory for the kernel's state"))?;
    Ok(base.join("locket"))
}

/// Returns a secret: typed at the terminal after `prompt`, without echo, or else standard input
/// to its end.
fn read_secret(prompt: &str) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    if std::io::stdin().is_terminal() {
        let line = rpassword::prompt_password(prompt).context("failed to read the secret")?;
        return Ok(zeroize::Zeroizing::new(line.into_bytes()));
    }
    let mut value = zeroize::Zeroizing::new(Vec::new());
    std::io::stdin()
        .read_to_end(&mut value)
        .context("failed to read the secret")?;
    Ok(value)
}

/// Runs the kernel of the host whose credential is the file `credential`, its state under
/// `state` and the components of the release in `components` in its store, until a signal ends
/// it.
async fn kernel(credential: &Path, state: PathBuf, components: &Path) -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .init();
    let credential = Credential::<Host>::read(credential)
        .with_context(|| format!("failed to read the credential `{}`", credential.display()))?;
    let keys = ssh::Keys::from(credential.seed());
    let wire = Iroh::bind(&credential)
        .await
        .context("failed to bind the endpoint")?;
    let directories = Directories {
        root: "/".into(),
        state,
    };
    let builder = Kernel::host(credential, wire, directories.clone());
    let room = blob::Room::Disk(directories.state.join(native::BLOB));
    let (builder, _) = host::natives(
        builder,
        &keys,
        &directories,
        room,
        Arc::new(System),
        components,
    )
    .await?;
    let kernel = builder.start().context("failed to start the kernel")?;
    let mut terminate = signal(SignalKind::terminate()).context("failed to watch for SIGTERM")?;
    tokio::select! {
        interrupted = tokio::signal::ctrl_c() => interrupted.context("failed to watch for SIGINT")?,
        _ = terminate.recv() => {}
    }
    drop(kernel);
    Ok(())
}
