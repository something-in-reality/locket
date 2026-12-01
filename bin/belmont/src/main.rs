//! belmont: the command that declares, publishes and reaches a cluster, and each host's process.
//!
//! `main` parses the command line and dispatches to one verb, each a module with one `run`. A verb
//! declares or reaches, as [`KINDS`] states: a declaring verb reads the infrastructure directory,
//! and a reaching verb the cluster's name and pinned identity alone, from the infrastructure
//! directory or this machine's membership. The verbs share what they reach the cluster with: the
//! [`Settings`] the command line names, through which every verb finds its cluster and the root
//! seed, and `cluster::Reach`: this process's endpoint, which the cluster's key admits to each
//! host, and through it the cluster's log. `belmont daemon` is a host's process: on Linux, the
//! one systemd runs on a NixOS host, which the crate `daemon` holds; on a Mac, the one launchd
//! runs, which serves exec alone (`darwin::serve`).

mod apply;
mod bootstrap;
mod build;
mod cluster;
mod columns;
mod darwin;
mod exec;
mod linux_builder;
mod locked;
mod read;
mod secret;
mod seed;
mod settings;
mod status;
mod style;
mod terminal;
mod update;

use std::io;
use std::process::ExitCode;

use ::build::InputName;
use clap::builder::styling::{AnsiColor, Styles};
use clap::{CommandFactory as _, Parser, Subcommand};
use clap_complete::CompleteEnv;
use identity::Name;

use crate::apply::Verb;
use crate::exec::Target;
use crate::settings::Settings;

/// The styles of the help and of clap's errors.
const STYLES: Styles = Styles::styled()
    .header(AnsiColor::Green.on_default().bold())
    .usage(AnsiColor::Green.on_default().bold())
    .literal(AnsiColor::Cyan.on_default().bold())
    .placeholder(AnsiColor::Cyan.on_default())
    .error(AnsiColor::Red.on_default().bold())
    .valid(AnsiColor::Cyan.on_default().bold())
    .invalid(AnsiColor::Yellow.on_default().bold());

/// The verbs of each kind, which the help states after the list of verbs.
const KINDS: &str = "\
plan, apply, update, build and secret declare: they read the infrastructure directory, the nearest
of the current directory, or -C's, and its parents that holds clusters/ or services/.
status, exec and read reach: they read the cluster from the infrastructure directory or, outside
one, from /etc/belmont/cluster.toml, which every machine of a cluster holds.";

/// Run your NixOS machines, your Mac and your service accounts from one declared directory
#[derive(Debug, Parser)]
#[command(
    name = "belmont",
    version,
    styles = STYLES,
    arg_required_else_help = true,
    after_help = KINDS
)]
struct Arguments {
    #[command(flatten)]
    settings: Settings,
    #[command(subcommand)]
    command: Command,
}

/// The verbs, in the order the help lists them.
#[derive(Debug, Subcommand)]
enum Command {
    /// Show what apply would change
    ///
    /// Plans the machines against the cluster's log and the services against each account, and
    /// prints both plans with each question apply would ask. It changes no host or account and
    /// creates no seed; it says which of the cluster's lock files it wrote.
    Plan,
    /// Make the machines and services what the infrastructure directory declares
    ///
    /// Plans as plan does, asks at the terminal before it deletes, archives, replaces or changes
    /// what it cannot undo, and before it takes this Mac for a host, then makes the changes: it
    /// switches this Mac, publishes each NixOS host's system, and follows each host until it runs
    /// it. Without a terminal, each question's item is left as it is.
    Apply,
    /// Lock the cluster's inputs again
    ///
    /// Locks the named inputs of the cluster's flake again, every input when none is named, and
    /// prints each input whose revision moved. It changes no host; plan and apply then use the
    /// new flake.lock. The input belmont follows the belmont that runs.
    Update {
        /// An input of the cluster's flake, as nixpkgs or an input a module states
        input: Vec<InputName>,
    },
    /// Show each host's state, declared system and running system
    ///
    /// Reads the cluster's log and prints a row per host: its progress toward the system the
    /// newest apply declared for it, that system, and the system it runs, with when it said so.
    Status,
    /// Open a shell or run a command on a host
    ///
    /// Connects to a NixOS host with ssh through the cluster's network, as USER or the local
    /// user. With a command after --, it runs the command there; without one, it opens the
    /// user's login shell.
    Exec {
        /// The host, and the user to log in as
        #[arg(value_name = "[USER@]HOST")]
        host: Target,
        /// The command and its arguments
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Print a topic's records
    ///
    /// Prints each record of the topic the cluster's log holds, one per line: its offset, time,
    /// author and payload.
    Read {
        /// The topic
        topic: read::Topic,
        /// Keep printing records as the log stores them
        #[arg(long)]
        follow: bool,
    },
    /// Build a new host's image, or a guest's disk
    ///
    /// For a host with a machine of its own, writes HOST.raw, the image its machine boots, with
    /// the host's credential. For a guest, writes its disk where its hypervisor boots it, and
    /// runs on that hypervisor.
    Build {
        /// The host
        host: Name,
    },
    /// Seal a secret from standard input
    ///
    /// Reads standard input to its end and seals it under the root seed into PATH, below the
    /// infrastructure directory. apply opens it for each host that reads it.
    Secret {
        /// The secret's path in the infrastructure directory, ending in .secret
        path: ::declaration::Secret,
    },
    /// Create the root seed
    ///
    /// Every key of each cluster derives from the root seed. The seed is written at --seed, and
    /// a seed already there is kept.
    Seed {
        #[command(subcommand)]
        command: Seed,
    },
    /// The ssh ProxyCommand exec configures: standard streams to a host's exec
    #[command(hide = true)]
    Proxy {
        /// The host
        host: Name,
    },
    #[command(flatten)]
    Daemon(daemon::Command),
    /// A Mac's process, which launchd runs: exec, as the darwin host HOST
    #[cfg(target_os = "macos")]
    #[command(name = "daemon", hide = true)]
    Darwin {
        /// The darwin host this Mac is
        host: Name,
    },
}

/// What `belmont seed` does.
#[derive(Debug, Subcommand)]
enum Seed {
    /// Create the root seed
    New,
}

#[tokio::main]
async fn main() -> ExitCode {
    // `COMPLETE=<shell> belmont` prints the shell's completion script; a shell that sources it
    // runs belmont with `COMPLETE` set to complete a line.
    CompleteEnv::with_factory(Arguments::command).complete();
    let arguments = Arguments::parse();
    // The daemon's events reach the journal through its own subscriber; a verb's reach standard
    // error when `RUST_LOG` turns them on, and its errors the terminal through `run`'s result.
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
        Err(error) if is_broken_pipe(&error) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("belmont: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Runs the verb `arguments` names, and returns the process's exit code.
async fn run(arguments: Arguments) -> anyhow::Result<ExitCode> {
    let settings = &arguments.settings;
    match arguments.command {
        Command::Plan => return apply::run(settings, Verb::Plan).await,
        Command::Apply => return apply::run(settings, Verb::Apply).await,
        Command::Update { input } => update::run(settings, input).await?,
        Command::Status => status::run(settings).await?,
        Command::Exec { host, command } => match exec::run(settings, host, command).await? {},
        Command::Read { topic, follow } => read::run(settings, topic, follow).await?,
        Command::Build { host } => build::run(settings, &host).await?,
        Command::Secret { path } => secret::run(settings, &path)?,
        Command::Seed { command: Seed::New } => seed::run(settings)?,
        Command::Proxy { host } => exec::proxy(settings, &host).await?,
        Command::Daemon(command) => command.run().await?,
        #[cfg(target_os = "macos")]
        Command::Darwin { host } => darwin::serve(settings, &host).await?,
    }
    Ok(ExitCode::SUCCESS)
}

/// Returns whether `error` is standard output's reader leaving, as `belmont read | head` does.
fn is_broken_pipe(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &[&str]) -> Result<Arguments, clap::Error> {
        Arguments::try_parse_from(std::iter::once("belmont").chain(line.iter().copied()))
    }

    fn command(line: &[&str]) -> Command {
        parse(line).expect("the line parses").command
    }

    #[test]
    fn command_line_is_well_formed() {
        Arguments::command().debug_assert();
    }

    // No verb prints the help and exits as clap does for a missing command.
    #[test]
    fn no_verb_prints_the_help() {
        let refused = parse(&[]).expect_err("no verb");
        assert_eq!(
            refused.kind(),
            clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }

    #[test]
    fn plan_apply_and_status_take_nothing() {
        assert!(matches!(command(&["plan"]), Command::Plan));
        assert!(matches!(command(&["apply"]), Command::Apply));
        assert!(matches!(command(&["status"]), Command::Status));
        for refused in [
            &["apply", "--dry-run"][..],
            &["apply", "--yes", "x"],
            &["apply", "--update"],
            &["apply", "dev"],
            &["plan", "dev"],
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
        assert!(refused.to_string().contains("an input's name"), "{refused}");
    }

    #[test]
    fn settings_precede_or_follow_the_verb() {
        let arguments =
            parse(&["--seed", "/seed", "plan", "-C", "/infrastructure"]).expect("a line");
        assert_eq!(
            arguments.settings.seed.as_deref(),
            Some(std::path::Path::new("/seed"))
        );
        assert_eq!(
            arguments.settings.directory.as_deref(),
            Some(std::path::Path::new("/infrastructure"))
        );
        let arguments =
            parse(&["status", "--directory", "here", "--cluster", "dev"]).expect("a line");
        assert_eq!(
            arguments.settings.cluster.as_ref().map(Name::as_str),
            Some("dev")
        );
        assert!(parse(&["--infrastructure", "/infrastructure", "plan"]).is_err());
    }

    #[test]
    fn build_takes_a_host_name() {
        let Command::Build { host } = command(&["build", "dev-3"]) else {
            panic!("expected build");
        };
        assert_eq!(host.as_str(), "dev-3");
        assert!(parse(&["build"]).is_err());
        assert!(parse(&["build", "Dev_3"]).is_err());
    }

    #[test]
    fn exec_takes_a_target_then_a_command_after_the_boundary() {
        assert!(parse(&["exec"]).is_err());
        let Command::Exec {
            host: target,
            command: argv,
        } = command(&["exec", "dev-3"])
        else {
            panic!("expected exec");
        };
        assert_eq!(
            (target.user.as_deref(), target.host.as_str()),
            (None, "dev-3")
        );
        assert!(argv.is_empty());

        let Command::Exec {
            host: target,
            command: argv,
        } = command(&["exec", "root@dev-3", "--", "ls", "-l", "--all"])
        else {
            panic!("expected exec");
        };
        assert_eq!(
            (target.user.as_deref(), target.host.as_str()),
            (Some("root"), "dev-3")
        );
        assert_eq!(argv, ["ls", "-l", "--all"]);

        assert!(parse(&["exec", "dev-3", "ls"]).is_err());
        assert!(parse(&["exec", "--", "ls"]).is_err());
        assert!(parse(&["exec", "@dev-3"]).is_err());
        assert!(parse(&["exec", "dyl@"]).is_err());
    }

    #[test]
    fn read_takes_a_record_topic_and_follow() {
        let Command::Read { topic, follow } = command(&["read", "status"]) else {
            panic!("expected read");
        };
        assert_eq!((topic, follow), (read::Topic::Status, false));
        let Command::Read { topic, follow } = command(&["read", "deploy", "--follow"]) else {
            panic!("expected read");
        };
        assert_eq!((topic, follow), (read::Topic::Deploy, true));
        assert!(parse(&["read"]).is_err());
        assert!(parse(&["read", "events"]).is_err());
    }

    #[test]
    fn secret_takes_a_path() {
        let Command::Secret { path } = command(&["secret", "users/dyl/home/.netrc.secret"]) else {
            panic!("expected secret");
        };
        assert_eq!(path.to_string(), "users/dyl/home/.netrc.secret");
        assert!(parse(&["secret", "users/dyl/.netrc"]).is_err());
    }

    #[test]
    fn proxy_takes_a_host_name() {
        let Command::Proxy { host } = command(&["proxy", "dev-3"]) else {
            panic!("expected proxy");
        };
        assert_eq!(host.as_str(), "dev-3");
        assert!(parse(&["proxy"]).is_err());
    }

    // On a Mac, `daemon` takes the darwin host's name.
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_daemon_takes_a_host_name() {
        let Command::Darwin { host } = command(&["daemon", "laptop"]) else {
            panic!("expected the Mac's daemon");
        };
        assert_eq!(host.as_str(), "laptop");
        assert!(parse(&["daemon"]).is_err());
    }

    #[test]
    fn seed_new_takes_nothing() {
        assert!(matches!(
            command(&["seed", "new"]),
            Command::Seed { command: Seed::New }
        ));
        assert!(parse(&["seed"]).is_err());
    }
}
