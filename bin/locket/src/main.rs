//! locket: the operator's commands over a locket's hosts and accounts.
//!
//! `main` parses the command line and dispatches to one command: a module of this crate, or a
//! call into the crate the command is about (`diff`, `deploy`, `status` and `build` into
//! [`deploy`]). Every command finds its locket and the key through [`Settings`], and reaches the
//! locket through [`deploy::Reach`]: an endpoint of its own key, signed by the locket's and
//! presented in the admission handshake, and through it the locket's log and blob store. The
//! providers and drivers it runs `deploy` with are those of the modules its cargo features link
//! ([`modules`]).
//!
//! # Builds
//!
//! `locket build OUTPUT...` builds flake outputs as a job on the log, which a builder of their
//! platform takes; it prints the build log, then each output's store path, fetched into this
//! machine's store, and exits with the build's status. SIGINT, SIGTERM or SIGHUP withdraws the
//! job and exits 130 ([`deploy::job`]). `locket build image HOST` builds the disk a host's new
//! machine boots, on this machine.

mod key;
mod logs;
mod modules;
mod new;
mod seal;
mod settings;
mod ssh;
mod terminal;
mod update;

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use ::build::InputName;
use anyhow::Context as _;
use clap::builder::styling::{AnsiColor, Styles};
use clap::{CommandFactory as _, FromArgMatches as _, Parser, Subcommand};
use clap_complete::CompleteEnv;
use deploy::render::{Closed, failed};
use deploy::{Consent, Deploy, Exit, Refusal, Verb};
use identity::Name;

use crate::modules::Modules;
use crate::settings::{HostRef, Settings};
use crate::ssh::Target;

/// The styles of the help and of clap's errors.
const STYLES: Styles = Styles::styled()
    .header(AnsiColor::Green.on_default().bold())
    .usage(AnsiColor::Green.on_default().bold())
    .literal(AnsiColor::Cyan.on_default().bold())
    .placeholder(AnsiColor::Cyan.on_default())
    .error(deploy::render::ERROR)
    .valid(AnsiColor::Cyan.on_default().bold())
    .invalid(AnsiColor::Yellow.on_default().bold());

/// Where a command's help sends its reader for the options every command takes.
const OPTIONS: &str = "locket --help lists the options every command takes.";

/// What `deploy` does and prints.
const DEPLOY: &str = "\
Prints what diff shows, asks once, applies it, and follows each host until it
runs its new system.

Examples:
  locket deploy
  locket deploy --yes                  without the question
  locket deploy --yes --reboot         without the question, rebooting hosts
  locket deploy --yes --delete         deleting the machines of removed hosts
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
  + new   ~ change   ± replaced   - removal   = unchanged";

/// What `cost` reads.
const COST: &str = "\
Reads each Google Cloud project's billing export, or else prices its machine
types: the last 30 days by service, and the total across the projects. Reads
the locket's file, accounts/ and the provider's token only.

Examples:
  locket cost
  locket cost work   one locket of a chain";

/// The examples of `status`.
const STATUS: &str = "\
Prints one line per host: `>` for this machine, the mark, the host, the kind of
its machine, its roles, and its age running or its stage while it changes.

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

Examples:
  locket new
  locket new chain
  locket new work";

/// How `seal` reads the secret.
const SEAL: &str = "\
At a terminal, asks for the secret without echoing it and takes it on Enter.
Otherwise reads standard input to its end, which is how a multi-line secret is
sealed. Writes the secret, sealed, at PATH; deploy opens it on each host that
reads it. A secret's path is part of its seal: --from OLD opens the file at OLD
and seals it as PATH.

A user's secret is users/<user>/secrets/<name>.secret, a module's
modules/<module>/<part>/secrets/<name>.secret, held by one of its parts, and a
file of accounts/ accounts/<path>/<name>.secret.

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
A builder of the outputs' platform builds them as a job on the log. Prints the
build log, then each output's store path; the outputs are fetched into this
machine's store, not rooted. SIGINT, SIGTERM or SIGHUP withdraws the job.

`locket build image HOST` writes the disk a NixOS host on a machine of its own
boots from to locket/LOCKET/HOST.raw below the cache directory ($XDG_CACHE_HOME,
else ~/.cache), replacing the one written before, and prints its path. deploy
makes the others through their drivers.

Examples:
  locket build .#checks.aarch64-linux.tests
  locket build .#checks.aarch64-linux.{clippy,tests}   one job
  locket build image dev-3";

/// What `logs` prints.
const LOGS: &str = "\
Reads the entries of locket's units the host forwards to the log, and prints
one per line: time, unit, priority, message. A time is an RFC 3339 timestamp or
a span before now, such as `1h`.

Examples:
  locket logs exeter                                every unit
  locket logs exeter locket-runner.service --since 1h   one unit, the last hour
  locket logs exeter --follow                       and each new entry";

/// Run your machines and accounts
#[derive(Debug, Parser)]
#[command(
    name = "locket",
    version = identity::VERSION,
    styles = STYLES,
    arg_required_else_help = true,
    disable_help_subcommand = true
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

/// What `locket build` builds besides flake outputs.
#[derive(Debug, Subcommand)]
enum BuildImage {
    /// Build the disk image a host's new machine boots
    Image {
        /// Host whose image to build: [LOCKET/]HOST
        host: HostRef,
    },
}

/// The commands, in the order the help lists them.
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
        /// Delete the machines of hosts removed from the locket's file without asking
        #[arg(long)]
        delete: bool,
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
    /// Show what each Google Cloud project costs
    #[command(after_help = COST)]
    Cost {
        /// Locket whose projects to read [default: the only one]
        locket: Option<Name>,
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
    /// Start a locket or a chain
    #[command(after_help = NEW)]
    New {
        /// Name of the locket, or `chain`
        name: Option<Name>,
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
    /// Build flake outputs on a builder, or a host's image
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
    /// Print a host's entries of locket's units
    #[command(after_help = LOGS)]
    Logs {
        /// Host whose entries to print: [LOCKET/]HOST
        host: HostRef,
        /// Unit whose entries to print, as `journalctl --unit` names it [default: every unit]
        unit: Option<String>,
        /// Print entries from TIME on
        #[arg(long, value_name = "TIME")]
        since: Option<logs::Moment>,
        /// Print entries up to TIME
        #[arg(long, value_name = "TIME")]
        until: Option<logs::Moment>,
        /// Keep printing entries as the log takes them
        #[arg(short, long)]
        follow: bool,
    },
    /// Print the help of locket or of a command
    #[command(hide = true)]
    Help {
        /// Command to print the help of
        command: Option<String>,
    },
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

#[tokio::main]
async fn main() -> ExitCode {
    // The process's one TLS provider, for the dependencies that take the process default.
    rustls::crypto::ring::default_provider()
        .install_default()
        .expect("no provider is installed before `main`'s");
    // `COMPLETE=<shell> locket` prints the shell's completion script; a shell that sources it
    // runs locket with `COMPLETE` set to complete a line.
    CompleteEnv::with_factory(command).complete();
    let arguments = parse(std::env::args_os()).unwrap_or_else(|error| error.exit());
    // A command's events reach standard error when `RUST_LOG` turns them on, and its errors the
    // terminal through `run`'s result.
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing_subscriber::filter::LevelFilter::OFF.into())
        .from_env_lossy();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .init();
    match run(arguments).await {
        Ok(exit) => exit,
        Err(error) if error.is::<Closed>() => ExitCode::SUCCESS,
        Err(error) => {
            failed("", &error);
            ExitCode::from(exit(&error))
        }
    }
}

/// Returns the exit of a command that failed with `error`: [`Exit::Usage`] for a deploy with no
/// terminal to ask at, and [`Exit::Failed`] otherwise.
fn exit(error: &anyhow::Error) -> Exit {
    match error.downcast_ref::<Refusal>() {
        Some(Refusal::Unasked { .. }) => Exit::Usage,
        _ => Exit::Failed,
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
            delete,
        } => {
            let consent = Consent {
                changes: yes,
                reboots: reboot,
                deletes: delete,
            };
            let verb = Verb::Deploy(consent);
            return Ok(pipeline(settings, locket, verb).await?.into());
        }
        Command::Diff { locket } => {
            return Ok(pipeline(settings, locket, Verb::Diff).await?.into());
        }
        Command::Cost { locket } => return Ok(cost(settings, locket).await?.into()),
        Command::Status {
            locket,
            watch,
            long,
        } => {
            let root = settings::root()?;
            let source = settings.source(locket.as_ref())?;
            let locket = source.locket(&root)?;
            let reach = source.reach(&root).await?;
            let shown = deploy::status::Shown { long, watch };
            let status = deploy::status::run(&reach, locket.as_ref(), shown);
            reach.close_after(status).await?;
        }
        Command::Ssh { host, command } => {
            return Ok(ssh::run(settings, host, &command).await?.into());
        }
        Command::New { name } => new::run(settings, name)?,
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
        } => return Ok(image(settings, &host).await?.into()),
        Command::Build {
            outputs,
            image: None,
        } => {
            let root = settings::root()?;
            let reach = settings.source(None)?.reach(&root).await?;
            let mut daemon = daemon().await?;
            let built = deploy::job::outputs(&reach, &outputs, &mut daemon);
            return Ok(reach.close_after(built).await?.into());
        }
        Command::Logs {
            host,
            unit,
            since,
            until,
            follow,
        } => {
            let query = logs::Query {
                unit,
                since,
                until,
                follow,
            };
            logs::run(settings, &host, query).await?;
        }
        Command::Help {
            command: Some(name),
        } => parse(["locket", &name, "--help"])
            .map(drop)
            .unwrap_or_else(|error| error.exit()),
        Command::Help { command: None } => command().print_help()?,
    }
    Ok(ExitCode::SUCCESS)
}

/// Runs `verb` over locket `locket`, or the only one, in the directory `settings` finds, under
/// the key, with the providers and drivers of the modules the binary links.
///
/// # Errors
///
/// The directory, the locket, the key or `accounts/` failing to read, the flake failing to lock,
/// and the run's.
async fn pipeline(settings: &Settings, locket: Option<Name>, verb: Verb) -> anyhow::Result<Exit> {
    let root = settings::root()?;
    let top = settings.top()?;
    let (_, file) = settings.locket(&top, locket.as_ref())?;
    let locket = settings::open(&file, &root)?;
    let mut daemon = daemon().await?;
    let flake = ::build::Flake::new(&mut daemon, &locket, &::build::source()).await;
    let flake = flake.context("failed to lock the locket's flake")?;
    let modules = Modules::open(&locket, &root)?;
    let linked = modules.linked();
    let reach = settings::reach(&locket.membership(), &root).await?;
    let deploy = Deploy {
        locket: &locket,
        root: &root,
        evaluate: &flake,
        linked: &linked,
        nix: PathBuf::from(nix::Daemon::SOCKET),
    };
    reach.close_after(deploy.run(&reach, verb)).await
}

/// Builds the image of `host` into `<locket>/` below locket's cache directory
/// ([`deploy::job::image`]).
///
/// # Errors
///
/// The key or the locket failing to read, the flake failing to lock, and the build's.
async fn image(settings: &Settings, host: &HostRef) -> anyhow::Result<Exit> {
    let root = settings::root()?;
    let top = settings.top()?;
    let (name, file) = settings.locket_of(&top, host, &root)?;
    let locket = settings::open(&file, &root)?;
    let mut daemon = daemon().await?;
    let flake = ::build::Flake::new(&mut daemon, &locket, &::build::source()).await;
    let flake = flake.context("failed to lock the locket's flake")?;
    let modules = Modules::open(&locket, &root)?;
    let linked = modules.linked();
    let deploy = Deploy {
        locket: &locket,
        root: &root,
        evaluate: &flake,
        linked: &linked,
        nix: PathBuf::from(nix::Daemon::SOCKET),
    };
    let directory = settings::cache()?.join(name.as_str());
    deploy::job::image(&deploy, &host.host, &directory).await
}

/// Prints what each Google Cloud project of locket `locket`, or the only one, costs; a project
/// whose read fails is reported after the rest and fails the command.
///
/// # Errors
///
/// The directory, the locket, the key or `accounts/` failing to read, and the cost's
/// ([`accounts::Accounts::cost`]).
#[cfg(feature = "accounts")]
async fn cost(settings: &Settings, locket: Option<Name>) -> anyhow::Result<Exit> {
    let root = settings::root()?;
    let (_, file) = settings.locket(&settings.top()?, locket.as_ref())?;
    let locket = settings::open(&file, &root)?;
    let modules = Modules::open(&locket, &root)?;
    let machines = locket.hosts().filter_map(|host| {
        let machine = host
            .machine()
            .filter(|machine| machine.kind == "google-cloud");
        Some((host.name(), machine?))
    });
    let costs = modules.accounts().cost(machines).await?;
    anstream::print!("{costs}");
    let mut exit = Exit::Converged;
    for (project, failure) in costs.failures() {
        let error = anyhow::Error::new(failure.clone());
        failed(
            "",
            &error.context(format!("failed to read the cost of project `{project}`")),
        );
        exit = Exit::Failed;
    }
    Ok(exit)
}

/// Refuses `cost` in a build without the module that reads accounts.
///
/// # Errors
///
/// Always.
#[cfg(not(feature = "accounts"))]
async fn cost(_: &Settings, _: Option<Name>) -> anyhow::Result<Exit> {
    let help = "build `locket` with its cargo feature `accounts`";
    Err(deploy::render::Help::new("`cost` reads no accounts in this build", help).into())
}

/// Connects to the local nix daemon.
///
/// # Errors
///
/// The daemon failing to connect.
async fn daemon() -> anyhow::Result<nix::Daemon> {
    let daemon = nix::Daemon::connect(nix::Daemon::SOCKET).await;
    daemon.context("failed to connect to the nix daemon")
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

    // The help lists the commands, in their order, under one heading.
    #[test]
    fn help_lists_the_commands() {
        let help = super::command().render_help().to_string();
        expect![[r#"
            Run your machines and accounts

            Usage: locket [OPTIONS] <COMMAND>

            Commands:
              deploy  Deploy the locket
              diff    Show what would change
              status  Show hosts
              cost    Show what each Google Cloud project costs
              ssh     Connect to a host
              new     Start a locket or a chain
              seal    Seal a secret
              key     Print or restore the key as words
              update  Update pinned inputs
              build   Build flake outputs on a builder, or a host's image
              logs    Print a host's entries of locket's units

            Options:
              -C <DIR>       Run in DIR
              -h, --help     Print help
              -V, --version  Print version
        "#]]
        .assert_eq(&help);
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
            .find_subcommand_mut("diff")
            .expect("diff")
            .render_help()
            .to_string();
        expect![[r#"
            Show what would change

            Usage: diff [LOCKET]

            Arguments:
              [LOCKET]  Locket to compare [default: the only one]

            Options:
              -h, --help  Print help

            Changes nothing.

            Examples:
              locket diff
              locket diff work   one locket of a chain

            Marks:
              + new   ~ change   ± replaced   - removal   = unchanged

            locket --help lists the options every command takes.
        "#]]
        .assert_eq(&help);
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
                delete: false,
            }
        ));
        for yes in ["-y", "--yes"] {
            assert!(matches!(
                command(&["deploy", yes, "work"]),
                Command::Deploy { locket: Some(locket), yes: true, reboot: false, delete: false }
                    if locket.as_str() == "work"
            ));
        }
        assert!(matches!(
            command(&["deploy", "--yes", "--reboot", "--delete"]),
            Command::Deploy {
                yes: true,
                reboot: true,
                delete: true,
                ..
            }
        ));
        assert!(matches!(
            command(&["diff", "work"]),
            Command::Diff { locket: Some(locket) } if locket.as_str() == "work"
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
            &["deploy", "a", "b"],
            &["diff", "Dev_3"],
            &["apply"],
            &["daemon"],
            &["log", "status"],
        ] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }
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
        let host = host(&["build", "image", "work/dev-3"]);
        assert_eq!(
            (host.locket.as_ref().map(Name::as_str), host.host.as_str()),
            (Some("work"), "dev-3")
        );
        for refused in [&["build"][..], &["build", "image"], &["image", "dev-3"]] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn ssh_takes_a_target_then_a_command_after_the_boundary() {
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
        assert!(parse(&["ssh", "@dev-3"]).is_err());
    }

    #[test]
    fn logs_take_a_host_a_unit_and_times() {
        let Command::Logs {
            host,
            unit,
            since,
            follow,
            ..
        } = command(&["logs", "exeter", "locket.service", "--since", "1h", "-f"])
        else {
            panic!("expected logs");
        };
        assert_eq!(host.to_string(), "exeter");
        assert_eq!(unit.as_deref(), Some("locket.service"));
        assert!(matches!(since, Some(logs::Moment::Ago(_))));
        assert!(follow);
        assert!(parse(&["logs", "exeter", "--since", "yesterday"]).is_err());
    }

    #[test]
    fn seal_takes_a_path_and_where_it_moved_from() {
        let Command::Seal { path, from } = command(&[
            "seal",
            "users/dyl/secrets/netrc.secret",
            "--from",
            "users/dyl/home/.netrc.secret",
        ]) else {
            panic!("expected seal");
        };
        assert_eq!(path.to_string(), "users/dyl/secrets/netrc.secret");
        assert_eq!(from, Some(PathBuf::from("users/dyl/home/.netrc.secret")));
        assert!(parse(&["seal", "users/dyl/home/.netrc.secret"]).is_err());
    }
}
