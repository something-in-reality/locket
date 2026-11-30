//! belmont: the command that declares, publishes and reaches a cluster, and each host's process.
//!
//! `main` parses the command line and dispatches to one verb, each a module with one `run`. The
//! verbs share what they reach the cluster with, each built once: the [`Settings`] the command
//! line or the environment names, through which every verb opens its declaration, and
//! `cluster::Cluster`: the declaration, and this process's endpoint, which the cluster's key
//! admits to each host, and through it the cluster's log. `belmont daemon` is the process a
//! host's service manager runs, and the module [`daemon`] holds it.

mod apply;
mod build;
mod cluster;
mod columns;
mod daemon;
mod exec;
mod guest;
mod hosts;
mod pin;
mod read;
mod secret;
mod seed;
mod settings;

use std::io;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use identity::Name;
use lock::{InputName, Update};

use crate::exec::Target;
use crate::settings::Settings;

/// The command line.
#[derive(Debug, Parser)]
#[command(
    name = "belmont",
    version,
    about = "Declared clusters of NixOS hosts and Macs",
    override_usage = "belmont                    each host: declared, progress, running
       belmont apply [--update [<name>...]] [--dry-run] [--delete <resource>...] [--replace <host>...]
                                  plan, publish, make the provider changes, and report each
                                  build and switch
       belmont build <host>       enrol a host: a new machine's image, or a Mac's system and
                                  the root command that activates it
       belmont exec [[<user>@]<host> [-- <command>]]
       belmont read <topic> [--follow]
       belmont secret <path>      seal a secret from standard input
       belmont seed new           create the root seed
       belmont daemon --config <path> --secrets <path> --sessions <path>
                                  a host's process, which its service manager runs",
    help_template = "{about}\n\n{usage-heading} {usage}\n\nOptions:\n{options}"
)]
struct Arguments {
    #[command(flatten)]
    settings: Settings,
    #[command(subcommand)]
    command: Option<Command>,
}

/// The verbs.
#[derive(Debug, Subcommand)]
enum Command {
    /// plan, publish, make the provider changes, and report each build and switch
    #[command(
        override_usage = "belmont apply [--update [<name>...]] [--dry-run] [--delete <resource>...] [--replace <host>...]"
    )]
    Apply {
        /// Resolve the named inputs' pins again, as `nixpkgs` or a fragment's input; alone, every pin
        #[arg(long, value_name = "name", num_args = 0.., value_parser = updated)]
        update: Option<Vec<InputName>>,
        /// Print the plan, and append nothing
        #[arg(long)]
        dry_run: bool,
        /// Agree to the deletion of the resource, as the plan prints it, that the plan removes or
        /// replaces, when standard input is no terminal to ask at; a repository is archived
        #[arg(long, value_name = "resource")]
        delete: Vec<String>,
        /// Replace the host's machine: its instance, deleted with its disk, or a guest's disk,
        /// then create it again
        #[arg(long, value_name = "host")]
        replace: Vec<Name>,
    },
    /// enrol a host: a new machine's image, or a Mac's system and the root command that activates it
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
        /// The secret's path in the infra directory, ending in `.secret`
        #[arg(value_name = "path")]
        path: ::lock::Secret,
    },
    /// the root seed
    Seed {
        #[command(subcommand)]
        command: Seed,
    },
    #[command(flatten)]
    Daemon(daemon::Command),
}

/// Parses the name of an input whose pin `--update` resolves again. The belmont pin is the commit
/// of the `belmont` that runs, so `--update` refuses it.
fn updated(text: &str) -> Result<InputName, String> {
    let name = text
        .parse::<InputName>()
        .map_err(|error| error.to_string())?;
    if name.as_str() == InputName::BELMONT {
        return Err(String::from(
            "the belmont pin is the commit of the `belmont` that runs: a newer `belmont` moves it",
        ));
    }
    Ok(name)
}

/// What `belmont seed` does.
#[derive(Debug, Subcommand)]
enum Seed {
    /// create the root seed
    New,
}

#[tokio::main]
async fn main() -> ExitCode {
    let arguments = Arguments::parse();
    // A verb's errors reach the terminal through `run`'s result, and `RUST_LOG` turns on the
    // libraries' events; the daemon's events reach the platform's log through its own subscriber.
    if !matches!(arguments.command, Some(Command::Daemon(_))) {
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
        None => hosts::run(settings).await?,
        Some(Command::Apply {
            update,
            dry_run,
            delete,
            replace,
        }) => {
            let update = match update {
                Some(names) if names.is_empty() => Update::Every,
                Some(names) => Update::Named(names.into_iter().collect()),
                None => Update::default(),
            };
            let options = apply::Options {
                update,
                dry_run,
                delete: delete.into_iter().collect(),
                replace: replace.into_iter().collect(),
            };
            return apply::run(settings, options).await;
        }
        Some(Command::Build { host }) => build::run(settings, &host).await?,
        Some(Command::Exec { target, command }) => {
            return exec::run(settings, target, command).await;
        }
        Some(Command::Read { topic, follow }) => read::run(settings, topic, follow).await?,
        Some(Command::Secret { path }) => secret::run(settings, &path)?,
        Some(Command::Seed { command: Seed::New }) => seed::run(settings)?,
        Some(Command::Daemon(command)) => command.run().await?,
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
    fn no_verb_lists_the_hosts() {
        assert!(command(&[]).is_none());
    }

    #[test]
    fn apply_takes_update_and_dry_run() {
        let apply = |line: &[&str]| match command(line) {
            Some(Command::Apply {
                update, dry_run, ..
            }) => (update, dry_run),
            other => panic!("expected apply, found {other:?}"),
        };
        assert_eq!(apply(&["apply"]), (None, false));
        assert_eq!(apply(&["apply", "--dry-run"]), (None, true));
        assert_eq!(apply(&["apply", "--update"]), (Some(Vec::new()), false));
        let names = |names: &[&str]| {
            let names = names
                .iter()
                .map(|name| name.parse().expect("an input's name"));
            Some(names.collect::<Vec<InputName>>())
        };
        assert_eq!(
            apply(&["apply", "--update", "nixpkgs", "--dry-run"]),
            (names(&["nixpkgs"]), true)
        );
        assert_eq!(
            apply(&["apply", "--update", "nixpkgs", "alt"]),
            (names(&["nixpkgs", "alt"]), false)
        );
        let refused = parse(&["apply", "--update", "nixpkgs", "belmont"]).expect_err("belmont");
        assert!(
            refused.to_string().contains("the `belmont` that runs"),
            "{refused}"
        );
        let refused = parse(&["apply", "--update", "a.b"]).expect_err("no input's name");
        assert!(refused.to_string().contains("an input's name"), "{refused}");
        assert!(parse(&["apply", "dev"]).is_err());
        let Some(Command::Apply {
            delete, replace, ..
        }) = command(&[
            "apply",
            "--delete",
            "github/012/repository/012-dev/notes",
            "--replace",
            "cloud",
            "--replace",
            "dev-3",
        ])
        else {
            panic!("expected apply");
        };
        assert_eq!(delete, ["github/012/repository/012-dev/notes"]);
        assert_eq!(
            replace.iter().map(Name::as_str).collect::<Vec<_>>(),
            ["cloud", "dev-3"]
        );
        assert!(parse(&["apply", "--replace", "Cloud"]).is_err());
        assert!(parse(&["lock"]).is_err());
    }

    #[test]
    fn settings_precede_or_follow_the_verb() {
        let arguments = parse(&["--seed", "/seed", "apply", "--infra", "/infra"]).expect("a line");
        assert_eq!(
            arguments.settings.seed.as_deref(),
            Some(std::path::Path::new("/seed"))
        );
        assert_eq!(arguments.settings.infra, std::path::Path::new("/infra"));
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
    fn secret_takes_a_path() {
        let Some(Command::Secret { path }) = command(&["secret", "users/dyl/home/.netrc.secret"])
        else {
            panic!("expected secret");
        };
        assert_eq!(path.to_string(), "users/dyl/home/.netrc.secret");
        assert!(parse(&["secret", "users/dyl/.netrc"]).is_err());
    }

    #[test]
    fn daemon_takes_its_paths() {
        let Some(Command::Daemon(daemon::Command::Daemon {
            config,
            secrets,
            sessions,
        })) = command(&[
            "daemon",
            "--config",
            "/c",
            "--secrets",
            "/s",
            "--sessions",
            "/var/lib/shpool",
        ])
        else {
            panic!("expected daemon");
        };
        assert_eq!(config, std::path::Path::new("/c"));
        assert_eq!(secrets, std::path::Path::new("/s"));
        assert_eq!(sessions, std::path::Path::new("/var/lib/shpool"));
        assert!(parse(&["daemon", "--config", "/c", "--secrets", "/s"]).is_err());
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
