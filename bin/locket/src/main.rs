//! The `locket` command: the operator's kernel, with a person in front of it.
//!
//! `status`, `logs` and `ssh` reach the locket this machine is a host of, by the host file its
//! system installs. Every other command of a locket runs among its files: in the current directory
//! or the nearest directory above it that holds them. `-C` names the files' directory, and every
//! command then reads them, so a machine that is no host, or a locket of a chain other than this
//! machine's, is reached by its files. A failure prints `error:` and its chain on one line. The
//! command exits 0 converged, 1 failed, 2 usage, 75 unfinished and 130 interrupted.

use std::io::{IsTerminal as _, Read as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anstyle::{AnsiColor, Style};
use anyhow::{Context as _, Result, anyhow};
use clap::{Args, CommandFactory as _, Parser, Subcommand};
use locket_cli::files;
use locket_cli::new::{self, New};
use locket_cli::watch::{self, Moment, Query, Shown};
use locket_cli::{
    Consent, Exit, HostRef, Machine, Operator, Refusal, Release, Within, cost, key, ssh, update,
};
use manifest::SecretFile;
use schema::{Name, Report};

/// The style of the label `error:`.
const ERROR: Style = AnsiColor::Red.on_default().bold();

/// Run your machines and accounts
#[derive(Debug, Parser)]
#[command(
    name = "locket",
    version = identity::VERSION,
    arg_required_else_help = true,
    disable_help_subcommand = true
)]
struct Arguments {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Verb,
}

/// The locket's directory, which every command takes.
#[derive(Debug, Args)]
struct Global {
    /// Run among the locket's files in DIR
    #[arg(short = 'C', value_name = "DIR", global = true)]
    directory: Option<PathBuf>,
}

/// The commands, in the order the help lists them.
#[derive(Debug, Subcommand)]
enum Verb {
    /// Deploy the locket
    Deploy {
        /// Locket to deploy [default: the only one]
        locket: Option<Name>,
        /// Make the changes as printed without asking
        #[arg(short, long)]
        yes: bool,
    },
    /// Show what would change
    Diff {
        /// Locket to compare [default: the only one]
        locket: Option<Name>,
    },
    /// Show hosts
    Status {
        /// Locket to show [default: the only one]
        locket: Option<Name>,
        /// Show the hosts again as records arrive, until interrupted
        #[arg(long)]
        watch: bool,
        /// Add each host's system beneath it
        #[arg(long)]
        long: bool,
    },
    /// Connect to a host
    Ssh {
        /// Host to connect to: [USER@][LOCKET/]HOST
        #[arg(value_name = "HOST")]
        target: String,
        /// Command to run [default: a login shell]
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Start a locket, a chain or an app
    #[command(args_conflicts_with_subcommands = true)]
    New {
        /// Name of the locket, or `chain`
        name: Option<Name>,
        #[command(subcommand)]
        app: Option<NewApp>,
    },
    /// Seal a secret
    Seal {
        /// Path of the secret, ending in .secret
        path: SecretFile,
        /// Seal the file at OLD as PATH and remove OLD
        #[arg(long, value_name = "OLD")]
        from: Option<PathBuf>,
    },
    /// Print or restore the key as words, or write a host's credential
    #[command(subcommand_required = true)]
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },
    /// Update pinned inputs
    Update {
        /// Inputs to update [default: all]
        input: Vec<String>,
    },
    /// Print the lines a host's components wrote to standard error
    Logs {
        /// Host whose lines to print: [LOCKET/]HOST
        host: HostRef,
        /// Component whose lines to print [default: every component]
        component: Option<Name>,
        /// Print lines from TIME on
        #[arg(long, value_name = "TIME")]
        since: Option<Moment>,
        /// Print lines up to TIME
        #[arg(long, value_name = "TIME")]
        until: Option<Moment>,
        /// Keep printing lines as the log takes them
        #[arg(short, long)]
        follow: bool,
    },
    /// Show what each account cost this month and last
    Cost {
        /// Locket whose accounts to show [default: the only one]
        locket: Option<Name>,
    },
}

/// What `locket new` starts besides a locket.
#[derive(Debug, Subcommand)]
enum NewApp {
    /// Start an app at ./NAME
    App {
        /// Name of the app
        name: Name,
    },
}

/// What `locket key` does.
#[derive(Debug, Subcommand)]
enum KeyAction {
    /// Print the key's 24 words at the terminal
    Export,
    /// Write the key from 24 words typed at the terminal
    Import,
    /// Write a host's credential to a new file, for a machine no provider makes
    Credential {
        /// The host: [LOCKET/]HOST
        host: HostRef,
        /// The file to write
        path: PathBuf,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    // `COMPLETE=<shell> locket` prints the shell's completion script; a shell that sources it
    // asks the command for each completion.
    clap_complete::CompleteEnv::with_factory(Arguments::command).complete();
    let arguments = Arguments::parse();
    match run(arguments).await {
        Ok(exit) => exit.into(),
        Err(error) => {
            let unasked = matches!(error.downcast_ref::<Refusal>(), Some(Refusal::Unasked));
            let error: &(dyn std::error::Error + 'static) = error.as_ref();
            anstream::eprintln!("{ERROR}error:{ERROR:#} {}", Report::new(error));
            if unasked {
                Exit::Usage.into()
            } else {
                Exit::Failed.into()
            }
        }
    }
}

/// Runs the command `arguments` names.
async fn run(arguments: Arguments) -> Result<Exit> {
    let named = arguments.global.directory.as_deref();
    let directory = named.unwrap_or(Path::new("."));
    let mut out = anstream::stdout();
    match arguments.command {
        Verb::Deploy { locket, yes } => {
            let consent = if yes { Consent::Yes } else { Consent::Ask };
            let (root, within) = (key::read()?, within(named)?);
            let deploy = locket_cli::deploy(
                &root,
                &within,
                locket.as_ref(),
                machine()?,
                consent,
                &mut out,
            );
            interruptible(deploy).await
        }
        Verb::Diff { locket } => {
            let (root, within) = (key::read()?, within(named)?);
            let diff = locket_cli::deploy(
                &root,
                &within,
                locket.as_ref(),
                machine()?,
                Consent::Diff,
                &mut out,
            );
            interruptible(diff).await
        }
        Verb::Status {
            locket,
            watch: watched,
            long,
        } => {
            let operator = operator(named, locket.as_ref()).await?;
            let shown = Shown {
                long,
                watch: watched,
            };
            interruptible(watch::status(&operator, shown, &mut out)).await
        }
        Verb::Logs {
            host,
            component,
            since,
            until,
            follow,
        } => {
            let operator = operator(named, host.locket.as_ref()).await?;
            let query = Query {
                host: host.host,
                component,
                since,
                until,
                follow,
            };
            interruptible(watch::logs(&operator, &query, &mut out)).await
        }
        Verb::Ssh {
            target,
            command: argv,
        } => {
            let (user, host) = match target.split_once('@') {
                Some((user, host)) if !user.is_empty() => (user.to_owned(), host),
                Some(_) => return Err(anyhow!("invalid target: missing user before `@`")),
                None => (local_user()?, target.as_str()),
            };
            let host: HostRef = host
                .parse()
                .with_context(|| format!("invalid host `{host}`"))?;
            let operator = operator(named, host.locket.as_ref()).await?;
            let code = ssh::ssh(&operator, &host.host, &user, &argv).await?;
            std::process::exit(code.into());
        }
        Verb::New {
            app: Some(NewApp::App { name }),
            ..
        } => {
            new::app(Path::new("."), &name, &release()?)?;
            anstream::eprintln!("wrote the app `{name}` in {name}/");
            Ok(Exit::Converged)
        }
        Verb::New { name, app: None } => {
            let directory = absolute(directory)?;
            let new: New = new::decide(&directory, name)?;
            anstream::eprintln!("{}", new::locket(&directory, &new, &machine()?).await?);
            Ok(Exit::Converged)
        }
        Verb::Seal { path, from } => {
            let directory = absolute(directory)?;
            let root = key::read()?;
            match from {
                Some(from) => {
                    files::moved(&root, &directory, &from, &path)?;
                    anstream::eprintln!("sealed `{path}` from `{}`", from.display());
                }
                None => {
                    let value = read_secret(&format!("secret for {path}: "))?;
                    files::seal(&root, &directory, &path, &value)?;
                    anstream::eprintln!("sealed `{path}`");
                }
            }
            Ok(Exit::Converged)
        }
        Verb::Key {
            action: KeyAction::Export,
        } => key::export().map(|()| Exit::Converged),
        Verb::Key {
            action: KeyAction::Import,
        } => key::import().map(|()| Exit::Converged),
        Verb::Key {
            action: KeyAction::Credential { host, path },
        } => {
            let within = Within::Named(absolute(directory)?);
            let opened = within.opened(&machine()?, host.locket.as_ref()).await?;
            key::credential(&key::read()?, &opened.locket, &host.host, &path)?;
            anstream::eprintln!("wrote the credential of `{host}` to {}", path.display());
            Ok(Exit::Converged)
        }
        Verb::Update { input } => update::run(&machine()?, &absolute(directory)?, &input, &mut out)
            .await
            .map(|()| Exit::Converged),
        Verb::Cost { locket } => {
            let (root, within) = (key::read()?, within(named)?);
            let cost = cost::cost(&root, &within, locket.as_ref(), machine()?, &mut out);
            interruptible(cost).await
        }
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

/// Returns `directory`, absolute.
fn absolute(directory: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(directory)
        .with_context(|| format!("failed to resolve `{}`", directory.display()))
}

/// Returns where the command finds the locket: the directory `-C` names, `named`, or else the
/// current one.
fn within(named: Option<&Path>) -> Result<Within> {
    Ok(match named {
        Some(named) => Within::Named(absolute(named)?),
        None => Within::Current(absolute(Path::new("."))?),
    })
}

/// Returns the operator of the locket `locket` this machine reaches: by the files `-C` names,
/// `named`, or else by this machine's host file.
async fn operator(named: Option<&Path>, locket: Option<&Name>) -> Result<Operator> {
    let (root, machine) = (key::read()?, machine()?);
    let address = within(named)?.address(&machine, locket).await?;
    Ok(Operator::new(&root, address, machine))
}

/// Returns this machine, with the release this build of `locket` is installed with and its
/// kernels' state in the user's state directory.
fn machine() -> Result<Machine> {
    Ok(Machine::this(release()?, state()?))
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

/// Returns the name of the user this process runs as: `$USER`.
fn local_user() -> Result<String> {
    std::env::var("USER").context("no user named and `$USER` is not set")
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

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    fn parse(line: &[&str]) -> Result<Arguments, clap::Error> {
        Arguments::try_parse_from(std::iter::once("locket").chain(line.iter().copied()))
    }

    fn verb(line: &[&str]) -> Verb {
        parse(line).expect("the line parses").command
    }

    #[test]
    fn the_command_line_is_well_formed() {
        Arguments::command().debug_assert();
    }

    // The help lists the commands, in their order.
    #[test]
    fn the_help_lists_the_commands() {
        let help = Arguments::command().render_help().to_string();
        expect![[r#"
            Run your machines and accounts

            Usage: locket [OPTIONS] <COMMAND>

            Commands:
              deploy  Deploy the locket
              diff    Show what would change
              status  Show hosts
              ssh     Connect to a host
              new     Start a locket, a chain or an app
              seal    Seal a secret
              key     Print or restore the key as words, or write a host's credential
              update  Update pinned inputs
              logs    Print the lines a host's components wrote to standard error
              cost    Show what each account cost this month and last

            Options:
              -C <DIR>       Run among the locket's files in DIR
              -h, --help     Print help
              -V, --version  Print version
        "#]]
        .assert_eq(&help);
    }

    // `deploy`, `diff` and `status` take a locket; `-C` is taken before or after a command.
    #[test]
    fn deploy_diff_and_status_take_a_locket() {
        assert!(matches!(
            verb(&["deploy"]),
            Verb::Deploy {
                locket: None,
                yes: false
            }
        ));
        for yes in ["-y", "--yes"] {
            assert!(matches!(
                verb(&["deploy", yes, "work"]),
                Verb::Deploy { locket: Some(locket), yes: true } if locket.as_str() == "work"
            ));
        }
        assert!(matches!(
            verb(&["status", "work", "--watch", "--long"]),
            Verb::Status {
                locket: Some(_),
                watch: true,
                long: true
            }
        ));
        let after = parse(&["diff", "-C", "/infrastructure"]).expect("after");
        assert_eq!(
            after.global.directory.as_deref(),
            Some(Path::new("/infrastructure"))
        );
        for refused in [&["deploy", "a", "b"][..], &["diff", "Dev_3"], &["apply"]] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }
    }

    // `logs` and `key credential` take `[LOCKET/]HOST`; `new` takes a name, `chain` or `app`.
    #[test]
    fn a_host_is_named_with_its_locket_where_the_chain_needs_it() {
        let Verb::Logs {
            host,
            component,
            since,
            follow,
            ..
        } = verb(&["logs", "work/exeter", "log", "--since", "1h", "-f"])
        else {
            panic!("expected logs");
        };
        assert_eq!(
            host,
            HostRef {
                locket: Some(Name::from_static("work")),
                host: Name::from_static("exeter"),
            }
        );
        assert_eq!(component.as_ref().map(Name::as_str), Some("log"));
        assert!(matches!(since, Some(Moment::Ago(_))));
        assert!(follow);
        assert!(parse(&["logs", "a/b/c"]).is_err());
        assert!(matches!(
            verb(&["new", "app", "site"]),
            Verb::New { name: None, app: Some(NewApp::App { name }) } if name.as_str() == "site"
        ));
        assert!(matches!(
            verb(&["new", "chain"]),
            Verb::New { name: Some(name), app: None } if name.as_str() == "chain"
        ));
        assert!(parse(&["new", "a", "b"]).is_err());
    }

    #[test]
    fn ssh_takes_a_target_then_a_command_after_the_boundary() {
        let Verb::Ssh {
            target,
            command: argv,
        } = verb(&["ssh", "root@work/dev-3", "--", "ls", "-l", "--all"])
        else {
            panic!("expected ssh");
        };
        assert_eq!(target, "root@work/dev-3");
        assert_eq!(argv, ["ls", "-l", "--all"]);
        assert!(parse(&["ssh", "dev-3", "ls"]).is_err());
    }
}
