//! belmont: the command that declares, publishes and reaches a cluster.
//!
//! `main` parses the command line and dispatches to one verb, each a module with one `run`. The
//! verbs share what they reach the cluster with, each built once: the [`Settings`] the
//! environment names, and `operator::Operator`: the declaration, and this process's endpoint,
//! which the cluster's key admits to each host, and through it the cluster's log.

mod build;
mod exec;
mod lock;
mod operator;
mod overview;
mod pin;
mod read;
mod secret;
mod seed;
mod settings;

use std::io;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use identity::Name;

use crate::exec::Target;
use crate::settings::Settings;

/// The command line.
#[derive(Debug, Parser)]
#[command(
    name = "belmont",
    version,
    about = "Declared clusters of NixOS hosts",
    override_usage = "belmont                    each host: deployed, running
       belmont lock               check, resolve, seal, publish
       belmont build <host>       the image for a new machine
       belmont exec [[<user>@]<host> [-- <command>]]
       belmont read <topic> [--follow]
       belmont secret <path>      seal a secret from standard input
       belmont seed new           create the root seed",
    help_template = "{about}\n\n{usage-heading} {usage}\n\nOptions:\n{options}{after-help}",
    after_help = "Settings:\n  \
        BELMONT_INFRA    the infra directory [default: the current directory]\n  \
        BELMONT_SEED     the root seed [default: $XDG_CONFIG_HOME/belmont/seed]\n  \
        BELMONT_CLUSTER  the cluster, when the infra directory declares several"
)]
struct Arguments {
    #[command(subcommand)]
    command: Option<Command>,
}

/// The verbs.
#[derive(Debug, Subcommand)]
enum Command {
    /// check, resolve, seal, publish
    Lock,
    /// the image for a new machine
    Build {
        /// The host the machine becomes
        #[arg(value_name = "host")]
        host: Name,
    },
    /// run a command or open a session on a host; alone, list each host's sessions
    #[command(override_usage = "belmont exec [[<user>@]<host> [-- <command>]]")]
    Exec {
        /// The host, as `<host>` or `<user>@<host>`; the user defaults to the local user's name
        #[arg(value_name = "[<user>@]<host>")]
        target: Option<Target>,
        /// The command to run, its standard streams wired to this terminal's
        #[arg(last = true, requires = "target", value_name = "command")]
        command: Vec<String>,
    },
    /// print a topic's records, one per line
    #[command(override_usage = "belmont read <topic> [--follow]")]
    Read {
        /// The topic
        #[arg(value_name = "topic")]
        topic: read::Topic,
        /// Keep printing records as the log stores them
        #[arg(long)]
        follow: bool,
    },
    /// seal a secret from standard input
    Secret {
        /// The intake's path in the infra directory, ending in `.secret`
        #[arg(value_name = "path")]
        path: ::lock::Intake,
    },
    /// the root seed
    Seed {
        #[command(subcommand)]
        command: Seed,
    },
}

/// What `belmont seed` does.
#[derive(Debug, Subcommand)]
enum Seed {
    /// create the root seed
    New,
}

#[tokio::main]
async fn main() -> ExitCode {
    // Errors reach the terminal through `run`'s result; `RUST_LOG` turns on the libraries' events.
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing_subscriber::filter::LevelFilter::OFF.into())
        .from_env_lossy();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .init();
    match run(Arguments::parse()).await {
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
    let settings = Settings::from_env()?;
    match arguments.command {
        None => overview::run(&settings).await?,
        Some(Command::Lock) => lock::run(&settings).await?,
        Some(Command::Build { host }) => build::run(&settings, &host).await?,
        Some(Command::Exec { target, command }) => {
            return exec::run(&settings, target, command).await;
        }
        Some(Command::Read { topic, follow }) => read::run(&settings, topic, follow).await?,
        Some(Command::Secret { path }) => secret::run(&settings, &path)?,
        Some(Command::Seed { command: Seed::New }) => seed::run(&settings)?,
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
    use clap::CommandFactory as _;

    use super::*;

    fn parse(line: &[&str]) -> Result<Arguments, clap::Error> {
        Arguments::try_parse_from(std::iter::once("belmont").chain(line.iter().copied()))
    }

    fn command(line: &[&str]) -> Option<Command> {
        parse(line).expect("the line parses").command
    }

    #[test]
    fn command_line_is_well_formed() {
        Arguments::command().debug_assert();
    }

    #[test]
    fn no_verb_is_the_overview() {
        assert!(command(&[]).is_none());
    }

    #[test]
    fn lock_takes_nothing() {
        assert!(matches!(command(&["lock"]), Some(Command::Lock)));
        assert!(parse(&["lock", "dev"]).is_err());
    }

    #[test]
    fn build_takes_a_host_name() {
        let Some(Command::Build { host }) = command(&["build", "dev-3"]) else {
            panic!("expected build");
        };
        assert_eq!(host.as_str(), "dev-3");
        assert!(parse(&["build"]).is_err());
        assert!(parse(&["build", "Dev_3"]).is_err());
    }

    #[test]
    fn exec_takes_a_target_then_a_command_after_the_boundary() {
        let Some(Command::Exec {
            target,
            command: argv,
        }) = command(&["exec"])
        else {
            panic!("expected exec");
        };
        assert!(target.is_none() && argv.is_empty());

        let Some(Command::Exec {
            target,
            command: argv,
        }) = command(&["exec", "dev-3"])
        else {
            panic!("expected exec");
        };
        let target = target.expect("a target");
        assert_eq!(
            (target.user.as_deref(), target.host.as_str()),
            (None, "dev-3")
        );
        assert!(argv.is_empty());

        let Some(Command::Exec {
            target,
            command: argv,
        }) = command(&["exec", "root@dev-3", "--", "ls", "-l", "--all"])
        else {
            panic!("expected exec");
        };
        let target = target.expect("a target");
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
        let Some(Command::Read { topic, follow }) = command(&["read", "status"]) else {
            panic!("expected read");
        };
        assert_eq!((topic, follow), (read::Topic::Status, false));
        let Some(Command::Read { topic, follow }) = command(&["read", "deploy", "--follow"]) else {
            panic!("expected read");
        };
        assert_eq!((topic, follow), (read::Topic::Deploy, true));
        assert!(parse(&["read"]).is_err());
        assert!(parse(&["read", "events"]).is_err());
    }

    #[test]
    fn secret_takes_an_intake() {
        let Some(Command::Secret { path }) = command(&["secret", "users/dyl/home/.netrc.secret"])
        else {
            panic!("expected secret");
        };
        assert_eq!(path.to_string(), "users/dyl/home/.netrc.secret");
        assert!(parse(&["secret", "users/dyl/.netrc"]).is_err());
    }

    #[test]
    fn seed_new_takes_nothing() {
        assert!(matches!(
            command(&["seed", "new"]),
            Some(Command::Seed { command: Seed::New })
        ));
        assert!(parse(&["seed"]).is_err());
    }
}
