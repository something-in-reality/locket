//! locket: the command that runs a locket's hosts and accounts, and each host's process.
//!
//! `main` parses the command line and dispatches to one command, each a module with one `run`.
//! The help lists the commands a person runs; `locket help --all` adds the plumbing, the
//! commands a host's units run. Every command finds its locket and the key through
//! [`Settings`], and reaches the locket through `reach::Reach`: this process's endpoint, which
//! the locket's key admits to each host, and through it the locket's log. `locket daemon` is a
//! host's process: on Linux, the one systemd runs on a NixOS host; on a Mac, the one launchd
//! runs (`darwin::serve`); the crate `daemon` holds both.
//!
//! # Builds
//!
//! `locket build OUTPUT...` builds flake outputs on a builder of their platform, as a job on the
//! log, and `locket build image HOST` the disk a host's new machine boots; with no builder of the
//! platform, this machine's nix builds, and the command says so in one line. It prints the build
//! log, then each output's store path, fetched into this machine's store, and exits with the
//! build's status; SIGINT, SIGTERM or SIGHUP withdraws the job and exits 130. A builder of a release before
//! `locket build` takes no job: the command withdraws a job none takes within a minute and says
//! so (`job`).

mod cost;
mod create;
mod credentials;
mod darwin;
mod deploy;
mod job;
mod key;
mod layout;
mod live;
mod logs;
mod new;
mod reach;
mod read;
mod report;
mod seal;
mod settings;
mod ssh;
mod status;
mod terminal;
mod token;
mod update;

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use ::build::InputName;
use clap::builder::styling::{AnsiColor, Styles};
use clap::{CommandFactory as _, FromArgMatches as _, Parser, Subcommand};
use clap_complete::CompleteEnv;
use identity::Name;

use crate::deploy::Verb;
use crate::settings::{HostRef, Settings};
use crate::ssh::Target;

/// The styles of the help and of clap's errors.
const STYLES: Styles = Styles::styled()
    .header(AnsiColor::Green.on_default().bold())
    .usage(AnsiColor::Green.on_default().bold())
    .literal(AnsiColor::Cyan.on_default().bold())
    .placeholder(AnsiColor::Cyan.on_default())
    .error(AnsiColor::Red.on_default().bold())
    .valid(AnsiColor::Cyan.on_default().bold())
    .invalid(AnsiColor::Yellow.on_default().bold());

/// The label `error:` that opens a failure on standard error, in the style of clap's errors.
struct Error;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let style = STYLES.get_error();
        write!(f, "{style}error:{style:#}")
    }
}

/// A failure with what its reader can do, which follows it as its own `help:` line, as rustc
/// prints one.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct Help {
    message: String,
    help: String,
}

impl Help {
    /// Returns the failure `message` with `help`.
    pub(crate) fn new(message: impl Into<String>, help: impl Into<String>) -> Help {
        Help {
            message: message.into(),
            help: help.into(),
        }
    }
}

/// Returns the help of the first error in `error`'s chain that carries one.
fn help(error: &anyhow::Error) -> Option<&str> {
    error.chain().find_map(|cause| {
        let declared = cause.downcast_ref::<declaration::Error>();
        (cause.downcast_ref::<Help>().map(|help| help.help.as_str()))
            .or_else(|| declared.and_then(declaration::Error::help))
    })
}

/// Prints `error` on standard error after `error:` and `subject`: its message, then its causes,
/// then its help as a line of its own.
pub(crate) fn failed(subject: &str, error: &anyhow::Error) {
    anstream::eprintln!("{Error} {subject}{error:?}");
    if let Some(help) = help(error) {
        advise(help);
    }
}

/// Returns `error` as `failed` prints it: its chain, then its help on a line of its own.
#[cfg(test)]
pub(crate) fn rendered(error: &anyhow::Error) -> String {
    match help(error) {
        Some(help) => format!("{error:?}\nhelp: {help}"),
        None => format!("{error:?}"),
    }
}

/// Prints `help` to standard error as rustc prints advice: a line of its own after `help:`.
pub(crate) fn advise(help: &str) {
    let style = anstyle::Style::new().bold();
    anstream::eprintln!("{style}help:{style:#} {help}");
}

/// Where the help sends its reader for the commands it does not list.
const PLUMBING: &str = "See 'locket help --all' for the commands hosts run.";

/// Where a command's help sends its reader for the options every command takes.
const OPTIONS: &str = "locket --help lists the options every command takes.";

/// What `deploy` does and prints.
const DEPLOY: &str = "\
Prints what diff shows, asks once, applies it, and follows each host until it
runs its new system. An account in accounts/ is held to its files: what it holds
and they do not name is removed.

Examples:
  locket deploy
  locket deploy --yes                  without the question
  locket deploy --yes --reboot         without the question, rebooting hosts
  locket deploy work                   one locket of a chain
  locket -C ~/infrastructure deploy    from another directory

Marks:
  ✓ done   ✗ failed   · left as it is   … in progress

Exit status:
  0 every host runs its system    1 failed, or declined    2 no terminal to ask at
  75 hosts still on their way     130 interrupted";

/// The marks and examples of `diff`.
const DIFF: &str = "\
Changes nothing.

Examples:
  locket diff
  locket diff work   one locket of a chain

Marks:
  + new   ~ change   - removal   = unchanged";

/// The examples of `status`.
const STATUS: &str = "\
Prints one line per host: `>` for this machine, the mark, the host, where it runs, its roles, and
its age running or its stage while it changes.

Examples:
  locket status
  locket status work --watch";

/// The examples of `ssh`.
const SSH: &str = "\
Examples:
  locket ssh dev                         a login shell
  locket ssh dev -- systemctl status     one command
  locket ssh root@dev -- journalctl -f   as another user
  locket ssh work/dev                    host dev of locket work";

/// What `new` writes.
const NEW: &str = "\
Outside a locket, writes locket.toml here for locket NAME, by default this
directory's name, and creates the key when there is none: ~/.config/locket/key,
or the file LOCKET_KEY names. It never replaces a key.

In a chain, writes chain/NAME.toml. `locket new chain` makes the locket here a
chain: it moves locket.toml to chain/<name>.toml, and nothing else changes.

`locket new app NAME`, outside a locket, writes the git repository of app NAME
at ./NAME: a WebAssembly component serving one page, whose `nix flake check`
builds it and serves a request through the runtime a host runs it in.

Examples:
  locket new
  locket new chain
  locket new work
  locket new app site";

/// How `seal` reads the secret.
const SEAL: &str = "\
At a terminal, asks for the secret without echoing it and takes it on Enter.
Otherwise reads standard input to its end, which is how a multi-line secret is
sealed. Writes the secret, sealed, at PATH; deploy opens it on each host that
reads it. A secret's path is part of its seal: --from OLD opens the file at OLD
and seals it as PATH.

A user's secret is users/<user>/secrets/<name>.secret, a module's
modules/<module>/<part>/secrets/<name>.secret, held by one of its parts, an
account's token accounts/<provider>/token.secret.

Examples:
  locket seal users/dyl/secrets/netrc.secret                             at the prompt
  locket seal modules/mail/stalwart/secrets/resend-key.secret < key.txt  from a file
  locket seal users/dyl/secrets/netrc.secret --from users/dyl/home/.netrc.secret";

/// What `key` prints and reads.
const KEY: &str = "\
The key is 32 bytes; its words are the 24 of the BIP-39 English list that spell
them, the last a checksum. `export` prints them, numbered, at the terminal and
nowhere else, for a copy on paper. `import` asks for them at the terminal
without echoing them and writes the key where there is none, ~/.config/locket/key
or the file LOCKET_KEY names; it never replaces a key.

Examples:
  locket key export
  locket key import";

/// The examples of `update`.
const UPDATE: &str = "\
Writes the lock file only; deploy changes the hosts.

Examples:
  locket update            every input
  locket update nixpkgs    one input";

/// Where `build` builds and what it prints.
const BUILD: &str = "\
A builder of the outputs' platform builds them as a job on the log; with none,
this machine's nix does, and says so. Prints the build log, then each output's
store path; the outputs are fetched into this machine's store, not rooted.
SIGINT, SIGTERM or SIGHUP withdraws the job.

`locket build image HOST` writes the disk a NixOS host on a machine of its own
boots from to locket/LOCKET/HOST.raw below the cache directory ($XDG_CACHE_HOME,
else ~/.cache), replacing the one written before, and prints its path. deploy
creates the others: a Mac, run on it; a guest, run on its hypervisor; a cloud
host's instance.

Examples:
  locket build .#checks.aarch64-linux.tests
  locket build .#checks.aarch64-linux.{clippy,tests}   one job
  locket build image dev-3";

/// What `logs` prints.
const LOGS: &str = "\
Reads the host's journal through its locket process, without a shell on it,
and prints one entry per line: time, unit, priority, message. A time is an
RFC 3339 timestamp or a span before now, such as `1h`.

Examples:
  locket logs exeter                         every unit
  locket logs exeter stalwart --since 1h     one unit, the last hour
  locket logs exeter locket --follow         and each new entry";

/// What `cost` reads and prints.
const COST: &str = "\
Reads what each Google Cloud project the locket's hosts run in is charged, and
each project whose file names its billing account's cost export,
`billing-export = \"<project>.<dataset>\"` in accounts/google-cloud/<project>.toml:
the current and the previous invoice month, after credits, by service, and each
month's total across the projects. Reads the locket's file, accounts/ and the
provider's token only; nothing is stored.

Examples:
  locket cost
  locket cost work   one locket of a chain";

/// The topics and examples of `log`.
const LOG: &str = "\
Prints one record per line: offset, time, author, payload.

Topics:
  declaration   what deploy declared
  deploy        the system each host was told to run
  status        what each host reported
  diagnostic    the journal of locket's units on each host

Examples:
  locket log status
  locket log diagnostic --follow";

/// Run your machines and accounts
#[derive(Debug, Parser)]
#[command(
    name = "locket",
    version = identity::VERSION,
    styles = STYLES,
    arg_required_else_help = true,
    disable_help_subcommand = true,
    after_help = PLUMBING
)]
struct Arguments {
    #[command(flatten)]
    settings: Settings,
    #[command(subcommand)]
    command: Command,
}

/// What `locket key` does.
#[derive(Debug, Subcommand)]
enum KeyAction {
    /// Print the key's 24 words at the terminal
    Export,
    /// Write the key from 24 words typed at the terminal
    Import,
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

/// What `locket build` builds besides flake outputs.
#[derive(Debug, Subcommand)]
enum BuildImage {
    /// Build the disk image a host's new machine boots
    Image {
        /// Host whose image to build: [LOCKET/]HOST
        host: HostRef,
    },
}

/// The commands, in the order the help lists them, then the plumbing.
#[derive(Debug, Subcommand)]
enum Command {
    /// Deploy the locket
    #[command(after_help = DEPLOY)]
    Deploy {
        /// Locket to deploy [default: the only one]
        locket: Option<Name>,
        /// Make the changes without asking
        #[arg(short, long)]
        yes: bool,
        /// Reboot the hosts whose new system changes their mounts without asking
        #[arg(long)]
        reboot: bool,
    },
    /// Show what would change
    #[command(after_help = DIFF)]
    Diff {
        /// Locket to compare [default: the only one]
        locket: Option<Name>,
    },
    /// Show hosts
    #[command(after_help = STATUS)]
    Status {
        /// Locket to show [default: the only one]
        locket: Option<Name>,
        /// Redraw the table as records arrive, until interrupted
        #[arg(long)]
        watch: bool,
        /// Add each host's system and description beneath it
        #[arg(long)]
        long: bool,
    },
    /// Connect to a host
    #[command(after_help = SSH)]
    Ssh {
        /// Host to connect to: [USER@][LOCKET/]HOST
        #[arg(value_name = "HOST")]
        host: Target,
        /// Command to run [default: a login shell]
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Start a locket, a chain or an app
    #[command(after_help = NEW, args_conflicts_with_subcommands = true)]
    New {
        /// Name of the locket, or `chain`
        name: Option<Name>,
        #[command(subcommand)]
        app: Option<NewApp>,
    },
    /// Seal a secret
    #[command(after_help = SEAL)]
    Seal {
        /// Path of the secret, ending in .secret
        path: ::declaration::Secret,
        /// Seal the file at OLD as PATH and remove OLD
        #[arg(long, value_name = "OLD")]
        from: Option<PathBuf>,
    },
    /// Print or restore the key as words
    #[command(after_help = KEY, subcommand_required = true)]
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },
    /// Update pinned inputs
    #[command(after_help = UPDATE)]
    Update {
        /// Inputs to update [default: all]
        input: Vec<InputName>,
    },
    /// Build flake outputs or a host's image on a builder
    #[command(
        after_help = BUILD,
        args_conflicts_with_subcommands = true,
        subcommand_negates_reqs = true
    )]
    Build {
        /// Flake outputs to build, as `nix build` names them
        #[arg(value_name = "OUTPUT", required = true)]
        outputs: Vec<String>,
        #[command(subcommand)]
        image: Option<BuildImage>,
    },
    /// Print a host's journal
    #[command(after_help = LOGS)]
    Logs {
        /// Host whose journal to print: [LOCKET/]HOST
        host: HostRef,
        /// Unit whose entries to print, as `journalctl --unit` names it [default: every unit]
        unit: Option<String>,
        /// Print entries from TIME on
        #[arg(long, value_name = "TIME")]
        since: Option<logs::Moment>,
        /// Print entries up to TIME
        #[arg(long, value_name = "TIME")]
        until: Option<logs::Moment>,
        /// Keep printing entries as the journal receives them
        #[arg(short, long)]
        follow: bool,
    },
    /// Print what the cloud projects cost
    #[command(after_help = COST)]
    Cost {
        /// Locket whose projects to read [default: the only one]
        locket: Option<Name>,
    },
    /// Print the locket's log
    #[command(hide = true, after_help = LOG)]
    Log {
        /// Topic to print, listed below
        #[arg(hide_possible_values = true)]
        topic: read::Topic,
        /// Keep printing records as they arrive
        #[arg(long)]
        follow: bool,
    },
    /// Print a signed token of one of the host's buckets
    #[command(hide = true)]
    Token {
        /// The host's P-256 key of the bucket, a PKCS#8 PEM private key
        #[arg(long, value_name = "PATH")]
        key: PathBuf,
        /// The token's subject, `<host>-<name>`
        #[arg(long)]
        subject: String,
        /// The token's audience, the full name of the bucket's provider
        #[arg(long)]
        audience: String,
    },
    /// Print the help of locket or of a command
    #[command(hide = true)]
    Help {
        /// List every command, the plumbing among them
        #[arg(long)]
        all: bool,
        /// Command to print the help of
        command: Option<String>,
    },
    #[command(flatten)]
    Daemon(daemon::Command),
}

/// Returns locket's command line: a command's help lists the command's own options, the options
/// of every command being on locket's.
fn command() -> clap::Command {
    let command = Arguments::command();
    let globals: Vec<clap::Arg> = command
        .get_arguments()
        .filter(|argument| argument.is_global_set())
        .map(|argument| argument.clone().hide(true))
        .collect();
    command.mut_subcommands(|command| {
        let after = match command.get_after_help() {
            Some(after) => format!("{after}\n\n{OPTIONS}"),
            None => OPTIONS.to_owned(),
        };
        command.args(&globals).after_help(after)
    })
}

/// Parses `line` as locket's command line.
fn parse<I, T>(line: I) -> Result<Arguments, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let mut command = command();
    let matches = command.try_get_matches_from_mut(line)?;
    Arguments::from_arg_matches(&matches).map_err(|error| error.format(&mut command))
}

/// Returns the help `locket help --all` prints: every command, the plumbing among them.
fn every_command() -> clap::Command {
    command()
        .mut_subcommands(|command| command.hide(false))
        .after_help(None::<&str>)
}

#[tokio::main]
async fn main() -> ExitCode {
    // `COMPLETE=<shell> locket` prints the shell's completion script; a shell that sources it
    // runs locket with `COMPLETE` set to complete a line.
    CompleteEnv::with_factory(command).complete();
    let arguments = parse(std::env::args_os()).unwrap_or_else(|error| error.exit());
    // The daemon's events reach the journal through its own subscriber; a command's reach
    // standard error when `RUST_LOG` turns them on, and its errors the terminal through `run`'s
    // result.
    if !matches!(arguments.command, Command::Daemon(_)) {
        let filter = tracing_subscriber::EnvFilter::builder()
            .with_default_directive(tracing_subscriber::filter::LevelFilter::OFF.into())
            .from_env_lossy();
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(io::stderr)
            .init();
    }
    match run(arguments).await {
        Ok(code) => code,
        Err(error) if error.is::<Closed>() => ExitCode::SUCCESS,
        Err(error) => {
            failed("", &error);
            ExitCode::FAILURE
        }
    }
}

/// Runs the command `arguments` names, and returns the process's exit code.
async fn run(arguments: Arguments) -> anyhow::Result<ExitCode> {
    let settings = &arguments.settings;
    match arguments.command {
        Command::Deploy {
            locket,
            yes,
            reboot,
        } => {
            let verb = Verb::Deploy { ask: !yes, reboot };
            return deploy::run(settings, &settings::key()?, locket, verb).await;
        }
        Command::Diff { locket } => {
            return deploy::run(settings, &settings::key()?, locket, Verb::Diff).await;
        }
        Command::Status {
            locket,
            watch,
            long,
        } => status::run(settings, locket.as_ref(), watch, long).await?,
        Command::Ssh { host, command } => return ssh::run(settings, host, &command).await,
        Command::New {
            app: Some(NewApp::App { name }),
            ..
        } => new::app(settings, &name)?,
        Command::New { name, app: None } => new::run(settings, name)?,
        Command::Seal { path, from } => seal::run(settings, &path, from.as_deref())?,
        Command::Key {
            action: KeyAction::Export,
        } => key::export()?,
        Command::Key {
            action: KeyAction::Import,
        } => key::import()?,
        Command::Update { input } => update::run(settings, input).await?,
        Command::Build {
            image: Some(BuildImage::Image { host }),
            ..
        } => return job::run(settings, job::Wanted::Image(host)).await,
        Command::Build {
            outputs,
            image: None,
        } => return job::run(settings, job::Wanted::Outputs(outputs)).await,
        Command::Logs {
            host,
            unit,
            since,
            until,
            follow,
        } => logs::run(settings, &host, unit, since, until, follow).await?,
        Command::Cost { locket } => return cost::run(settings, locket.as_ref()).await,
        Command::Log { topic, follow } => read::run(settings, topic, follow).await?,
        Command::Token {
            key,
            subject,
            audience,
        } => token::run(&key, &subject, &audience)?,
        Command::Help { all: true, .. } => every_command().print_help()?,
        Command::Help {
            command: Some(name),
            ..
        } => parse(["locket", &name, "--help"])
            .map(drop)
            .unwrap_or_else(|error| error.exit()),
        Command::Help { .. } => command().print_help()?,
        #[cfg(target_os = "linux")]
        Command::Daemon(command) => command.run().await?,
        #[cfg(target_os = "macos")]
        Command::Daemon(daemon::Command::Daemon(arguments)) => {
            darwin::serve(settings, arguments).await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Standard output's reader left, as `locket log | head` does: the commands that print records
/// stop, and the process exits 0.
#[derive(Debug, thiserror::Error)]
#[error("standard output closed")]
pub(crate) struct Closed;

/// Returns `error`, a failed write to standard output, as [`Closed`] when its reader left, and
/// as itself otherwise.
pub(crate) fn output(error: io::Error) -> anyhow::Error {
    if error.kind() == io::ErrorKind::BrokenPipe {
        Closed.into()
    } else {
        anyhow::Error::from(error).context("failed to write to standard output")
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    fn parse(line: &[&str]) -> Result<Arguments, clap::Error> {
        super::parse(std::iter::once("locket").chain(line.iter().copied()))
    }

    fn command(line: &[&str]) -> Command {
        parse(line).expect("the line parses").command
    }

    #[test]
    fn only_a_closed_output_is_closed() {
        let closed = output(io::ErrorKind::BrokenPipe.into()).context("failed to print");
        assert!(closed.is::<Closed>());
        assert!(!output(io::ErrorKind::StorageFull.into()).is::<Closed>());
        let elsewhere = anyhow::Error::from(io::Error::from(io::ErrorKind::BrokenPipe));
        assert!(!elsewhere.is::<Closed>());
    }

    // The help lists the commands a person runs, in their order, under one heading, and points
    // to `help --all`, which lists the plumbing too.
    #[test]
    fn help_lists_the_commands_and_help_all_the_plumbing() {
        let help = super::command().render_help().to_string();
        let listed: Vec<&str> = help
            .lines()
            .skip_while(|line| *line != "Commands:")
            .skip(1)
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        assert_eq!(
            listed,
            [
                "deploy", "diff", "status", "ssh", "new", "seal", "key", "update", "build", "logs",
                "cost"
            ]
        );
        assert!(help.trim_end().ends_with(PLUMBING), "{help}");
        let every = every_command().render_help().to_string();
        assert!(!every.contains(PLUMBING), "{every}");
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
              key     Print or restore the key as words
              update  Update pinned inputs
              build   Build flake outputs or a host's image on a builder
              logs    Print a host's journal
              cost    Print what the cloud projects cost

            Options:
              -C <DIR>       Run in DIR
              -h, --help     Print help
              -V, --version  Print version

            See 'locket help --all' for the commands hosts run.
        "#]]
        .assert_eq(&help);
        expect![[r#"
            Run your machines and accounts

            Usage: locket [OPTIONS] <COMMAND>

            Commands:
              deploy   Deploy the locket
              diff     Show what would change
              status   Show hosts
              ssh      Connect to a host
              new      Start a locket, a chain or an app
              seal     Seal a secret
              key      Print or restore the key as words
              update   Update pinned inputs
              build    Build flake outputs or a host's image on a builder
              logs     Print a host's journal
              cost     Print what the cloud projects cost
              log      Print the locket's log
              token    Print a signed token of one of the host's buckets
              help     Print the help of locket or of a command
              daemon   Run a host's process, as its service manager does
              switch   Switch the host to a system, and back on failure
              sshd     Serve one sshd on the standard streams, as a guest's vsock socket does
              secrets  Open the host's secrets below their link

            Options:
              -C <DIR>       Run in DIR
              -h, --help     Print help
              -V, --version  Print version
        "#]]
        .assert_eq(&every);
    }

    // A command takes `-C`, before or after its name, and its help lists its own options.
    #[test]
    fn command_takes_the_options_of_every_command() {
        let before = parse(&["-C", "/infrastructure", "status"]).expect("before");
        let after = parse(&["status", "-C", "/infrastructure"]).expect("after");
        assert_eq!(before.settings, after.settings);
        assert_eq!(
            before.settings.directory.as_deref(),
            Some(std::path::Path::new("/infrastructure"))
        );
        let help = super::command()
            .find_subcommand_mut("log")
            .expect("log")
            .render_help()
            .to_string();
        expect![[r#"
            Print the locket's log

            Usage: log [OPTIONS] <TOPIC>

            Arguments:
              <TOPIC>  Topic to print, listed below

            Options:
                  --follow  Keep printing records as they arrive
              -h, --help    Print help

            Prints one record per line: offset, time, author, payload.

            Topics:
              declaration   what deploy declared
              deploy        the system each host was told to run
              status        what each host reported
              diagnostic    the journal of locket's units on each host

            Examples:
              locket log status
              locket log diagnostic --follow

            locket --help lists the options every command takes.
        "#]]
        .assert_eq(&help);
        for retired in [
            &["--directory", "/infrastructure", "status"][..],
            &["--seed", "/seed", "status"],
            &["--cluster", "dev", "status"],
            &["--locket", "dev", "status"],
            &["--declaration", "/d", "status"],
        ] {
            assert!(parse(retired).is_err(), "{retired:?}");
        }
    }

    #[test]
    fn command_line_is_well_formed() {
        super::command().debug_assert();
    }

    // No command prints the help and exits as clap does for a missing command.
    #[test]
    fn no_command_prints_the_help() {
        let refused = parse(&[]).expect_err("no command");
        assert_eq!(
            refused.kind(),
            clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }

    #[test]
    fn deploy_diff_and_status_take_a_locket() {
        assert!(matches!(
            command(&["deploy"]),
            Command::Deploy {
                locket: None,
                yes: false,
                reboot: false,
            }
        ));
        for yes in ["-y", "--yes"] {
            assert!(matches!(
                command(&["deploy", yes, "work"]),
                Command::Deploy { locket: Some(locket), yes: true, reboot: false }
                    if locket.as_str() == "work"
            ));
        }
        assert!(matches!(
            command(&["deploy", "--yes", "--reboot"]),
            Command::Deploy {
                yes: true,
                reboot: true,
                ..
            }
        ));
        assert!(matches!(
            command(&["diff", "work"]),
            Command::Diff { locket: Some(locket) } if locket.as_str() == "work"
        ));
        assert!(matches!(
            command(&["status"]),
            Command::Status {
                locket: None,
                watch: false,
                long: false
            }
        ));
        assert!(matches!(
            command(&["status", "work", "--watch", "--long"]),
            Command::Status {
                locket: Some(_),
                watch: true,
                long: true
            }
        ));
        for refused in [
            &["deploy", "--dry-run"][..],
            &["deploy", "--update"],
            &["deploy", "a", "b"],
            &["diff", "Dev_3"],
            &["apply"],
            &["plan"],
            &["seed"],
            &["init"],
        ] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn update_takes_input_names() {
        let update = |line: &[&str]| match command(line) {
            Command::Update { input } => input,
            other => panic!("expected update, found {other:?}"),
        };
        assert!(update(&["update"]).is_empty());
        let names: Vec<InputName> = ["nixpkgs", "alt"]
            .iter()
            .map(|name| name.parse().expect("an input's name"))
            .collect();
        assert_eq!(update(&["update", "nixpkgs", "alt"]), names);
        let refused = parse(&["update", "a.b"]).expect_err("no input's name");
        assert_eq!(refused.kind(), clap::error::ErrorKind::ValueValidation);
    }

    #[test]
    fn build_takes_outputs_or_an_image_and_its_host() {
        let Command::Build {
            outputs,
            image: None,
        } = command(&["build", ".#checks.aarch64-linux.tests", ".#default"])
        else {
            panic!("expected build");
        };
        assert_eq!(outputs, [".#checks.aarch64-linux.tests", ".#default"]);
        let host = |line: &[&str]| match command(line) {
            Command::Build {
                image: Some(BuildImage::Image { host }),
                ..
            } => host,
            other => panic!("expected build image, found {other:?}"),
        };
        assert_eq!(host(&["build", "image", "dev-3"]).to_string(), "dev-3");
        let host = host(&["build", "image", "work/dev-3"]);
        assert_eq!(
            (host.locket.as_ref().map(Name::as_str), host.host.as_str()),
            (Some("work"), "dev-3")
        );
        for refused in [
            &["build"][..],
            &["build", "image"],
            &["build", "image", "Dev_3"],
            &["build", "image", "a", "b"],
            &["image", "dev-3"],
        ] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn new_takes_a_name_chain_or_app() {
        assert!(matches!(
            command(&["new"]),
            Command::New {
                name: None,
                app: None
            }
        ));
        assert!(matches!(
            command(&["new", "chain"]),
            Command::New { name: Some(name), app: None } if name.as_str() == "chain"
        ));
        assert!(matches!(
            command(&["new", "app", "site"]),
            Command::New { name: None, app: Some(NewApp::App { name }) } if name.as_str() == "site"
        ));
        assert!(parse(&["new", "app"]).is_err());
        assert!(parse(&["new", "a", "b"]).is_err());
    }

    #[test]
    fn ssh_takes_a_target_then_a_command_after_the_boundary() {
        assert!(parse(&["ssh"]).is_err());
        let Command::Ssh {
            host: target,
            command: argv,
        } = command(&["ssh", "dev-3"])
        else {
            panic!("expected ssh");
        };
        assert_eq!(
            (target.user.as_deref(), target.host.to_string()),
            (None, "dev-3".to_owned())
        );
        assert!(argv.is_empty());

        let Command::Ssh {
            host: target,
            command: argv,
        } = command(&["ssh", "root@dev-3", "--", "ls", "-l", "--all"])
        else {
            panic!("expected ssh");
        };
        assert_eq!(
            (target.user.as_deref(), target.host.to_string()),
            (Some("root"), "dev-3".to_owned())
        );
        assert_eq!(argv, ["ls", "-l", "--all"]);

        assert!(parse(&["ssh", "dev-3", "ls"]).is_err());
        assert!(parse(&["ssh", "--", "ls"]).is_err());
        assert!(parse(&["ssh", "@dev-3"]).is_err());
        assert!(parse(&["ssh", "dyl@"]).is_err());
    }

    #[test]
    fn read_takes_a_record_topic_and_follow() {
        let Command::Log { topic, follow } = command(&["log", "status"]) else {
            panic!("expected read");
        };
        assert_eq!((topic, follow), (read::Topic::Status, false));
        let Command::Log { topic, follow } = command(&["log", "deploy", "--follow"]) else {
            panic!("expected read");
        };
        assert_eq!((topic, follow), (read::Topic::Deploy, true));
        assert!(parse(&["log"]).is_err());
        assert!(parse(&["log", "events"]).is_err());
    }

    #[test]
    fn seal_takes_a_path_and_where_it_moved_from() {
        let Command::Seal { path, from } = command(&["seal", "users/dyl/secrets/netrc.secret"])
        else {
            panic!("expected seal");
        };
        assert_eq!(path.to_string(), "users/dyl/secrets/netrc.secret");
        assert_eq!(from, None);
        assert!(parse(&["seal", "users/dyl/home/.netrc.secret"]).is_err());
        let Command::Seal { from, .. } = command(&[
            "seal",
            "users/dyl/secrets/netrc.secret",
            "--from",
            "users/dyl/home/.netrc.secret",
        ]) else {
            panic!("expected seal");
        };
        assert_eq!(from, Some(PathBuf::from("users/dyl/home/.netrc.secret")));
        assert!(parse(&["seal", "x", "--from", "users/dyl/secrets/netrc.secret"]).is_err());
    }

    // On a Mac, `daemon` takes the darwin host's name, the process's configuration and the
    // secrets' link.
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_daemon_takes_a_host_name_and_its_paths() {
        let line = [
            "daemon",
            "laptop",
            "--config",
            "/nix/store/locket.toml",
            "--secrets",
            "/s",
        ];
        let Command::Daemon(daemon::Command::Daemon(daemon::Daemon {
            host,
            config,
            secrets,
        })) = command(&line)
        else {
            panic!("expected the Mac's daemon");
        };
        assert_eq!(host.as_str(), "laptop");
        assert_eq!(config, std::path::Path::new("/nix/store/locket.toml"));
        assert_eq!(secrets, std::path::Path::new("/s"));
        assert!(parse(&["daemon"]).is_err());
        assert!(parse(&line[..4]).is_err());
    }
}
