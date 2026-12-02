//! locket: the command that declares, publishes and reaches a cluster, and each host's process.
//!
//! `main` parses the command line and dispatches to one verb, each a module with one `run`. A verb
//! declares or reaches, as [`GROUPS`] states: a declaring verb reads the declaration, and a
//! reaching verb the cluster's name and identity alone, from the declaration or this machine's
//! membership. The verbs share what they reach the cluster with: the
//! [`Settings`] the command line names, through which every verb finds its cluster and the root
//! seed, and `cluster::Reach`: this process's endpoint, which the cluster's key admits to each
//! host, and through it the cluster's log. `locket daemon` is a host's process: on Linux, the
//! one systemd runs on a NixOS host; on a Mac, the one launchd runs (`darwin::serve`); the crate
//! `daemon` holds both.

mod apply;
mod build;
mod cluster;
mod create;
mod credentials;
mod darwin;
mod layout;
mod live;
mod read;
mod report;
mod seal;
mod seed;
mod settings;
mod ssh;
mod status;
mod terminal;
mod update;

use std::fmt::Write as _;
use std::io;
use std::process::ExitCode;

use ::build::InputName;
use clap::builder::styling::{AnsiColor, Styles};
use clap::{CommandFactory as _, FromArgMatches as _, Parser, Subcommand};
use clap_complete::CompleteEnv;
use identity::Name;

use crate::apply::Verb;
use crate::settings::Settings;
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

/// The verbs the help lists, under where each runs from.
const GROUPS: [(&str, &[&str]); 3] = [
    (
        "On the declaration",
        &["plan", "apply", "update", "build", "seal"],
    ),
    (
        "On the cluster, from the declaration or any machine of it",
        &["status", "ssh", "log"],
    ),
    ("Anywhere", &["seed"]),
];

/// How the declaration is found, which the help states after the options.
const DIRECTORY: &str = "\
The declaration is the nearest directory, from the current one up, that holds
clusters/ or services/. A cluster is the file clusters/<NAME>.toml.

locket <command> --help says more of each command.";

/// Where a verb's help sends its reader for the options every verb takes.
const OPTIONS: &str = "locket --help lists the options every command takes.";

/// The marks and examples of a plan.
const PLAN: &str = "\
Changes nothing.

Examples:
  locket plan
  locket --cluster prod plan   one of several clusters

Marks:
  + new   ~ change   - removal   = unchanged";

/// What `apply` does and prints.
const APPLY: &str = "\
Does what plan shows and asks nothing: an account named in services/ is held to the
declaration, so what it holds and the declaration does not name is removed. Follows each host
until it runs its new system.

Examples:
  locket apply
  locket -C ~/declaration apply   from another directory

Marks:
  ✓ done   ✗ failed   · left as it is   … in progress";

/// The examples of `status`.
const STATUS: &str = "\
Prints one line per host: `>` for this machine, the mark, the host, where it runs, its roles, and
its age running or its stage while it changes.

Examples:
  locket status
  locket --cluster prod status";

/// The examples of `update`.
const UPDATE: &str = "\
Writes the lock file only; apply changes the hosts.

Examples:
  locket update            every input
  locket update nixpkgs    one input
  locket update locket    the locket the hosts run";

/// The examples of `ssh`.
const SSH: &str = "\
Examples:
  locket ssh dev                         a login shell
  locket ssh dev -- systemctl status     one command
  locket ssh root@dev -- journalctl -f   as another user";

/// The topics and examples of `log`.
const LOG: &str = "\
Prints one record per line: offset, time, author, payload.

Topics:
  declaration   what apply declared
  deploy        the system each host was told to run
  status        what each host reported
  diagnostic    the journal of locket's units on each host

Examples:
  locket log status
  locket log diagnostic --follow";

/// What `build` writes.
const BUILD: &str = "\
Writes HOST.raw in the current directory: the disk a NixOS host on a machine
of its own boots from. apply creates the others: a Mac, run on it; a guest,
run on its hypervisor; a cloud host's instance.";

/// The examples of `seal`.
const SEAL: &str = "\
Reads the secret from standard input and writes it, sealed, at PATH in the
declaration. apply opens it on each host that reads it. A secret is sealed
with its path, so a moved one is sealed again with --from.

Examples:
  locket seal modules/backup/home/password.secret < password.txt
  locket seal modules/backup/home/password.secret --from users/dyl/home/password.secret";

/// What `seed` writes.
const SEED: &str = "\
Writes ~/.config/locket/seed, or the file --seed or LOCKET_SEED names.
Every key of a cluster derives from the seed. Refuses to replace a seed already
there.

Example:
  locket seed";

/// Run your NixOS machines, your Mac and your service accounts from one declared directory
#[derive(Debug, Parser)]
#[command(
    name = "locket",
    version = identity::VERSION,
    styles = STYLES,
    arg_required_else_help = true,
    disable_help_subcommand = true,
    after_help = DIRECTORY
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
    #[command(after_help = PLAN)]
    Plan,
    /// Make your machines and services match the declaration
    #[command(after_help = APPLY)]
    Apply,
    /// Update the cluster's flake inputs
    #[command(after_help = UPDATE)]
    Update {
        /// Inputs to update [default: all]
        input: Vec<InputName>,
    },
    /// Show what each host is and the system it runs
    #[command(after_help = STATUS)]
    Status {
        /// Redraw the table as records arrive, until interrupted
        #[arg(long)]
        watch: bool,
        /// Add each host's system and description beneath it
        #[arg(long)]
        long: bool,
    },
    /// Run a command or open a shell on a host
    #[command(after_help = SSH)]
    Ssh {
        /// Host to connect to; USER@HOST logs in as USER, HOST as you
        #[arg(value_name = "HOST")]
        host: Target,
        /// Command to run [default: a login shell]
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Print the cluster's log
    #[command(after_help = LOG)]
    Log {
        /// Topic to print, listed below
        #[arg(hide_possible_values = true)]
        topic: read::Topic,
        /// Keep printing records as they arrive
        #[arg(long)]
        follow: bool,
    },
    /// Build a host's disk image
    #[command(after_help = BUILD)]
    Build {
        /// Host to build
        host: Name,
    },
    /// Seal standard input into a secret of the declaration
    #[command(after_help = SEAL)]
    Seal {
        /// Path of the secret in the declaration, ending in .secret
        path: ::declaration::Secret,
        /// Seal the secret at OLD as PATH, and remove OLD, instead of reading standard input
        #[arg(long, value_name = "OLD")]
        from: Option<::declaration::Secret>,
    },
    /// Create the root seed
    #[command(after_help = SEED)]
    Seed,
    /// The ProxyCommand locket ssh configures: standard streams to a host's sshd
    #[command(hide = true)]
    Proxy {
        /// The host
        host: Name,
    },
    #[command(flatten)]
    Daemon(daemon::Command),
}

/// Returns locket's command line: its help lists the verbs under [`GROUPS`], and a verb's help
/// lists the verb's own options, the options of every verb being on locket's.
fn command() -> clap::Command {
    let command = Arguments::command();
    let (header, literal) = (STYLES.get_header(), STYLES.get_literal());
    let width = GROUPS
        .iter()
        .flat_map(|(_, verbs)| verbs.iter())
        .map(|verb| verb.len())
        .max()
        .unwrap_or_default();
    let mut verbs = String::new();
    for (heading, names) in GROUPS {
        let _ = writeln!(verbs, "{header}{heading}:{header:#}");
        for name in names {
            let about = command
                .find_subcommand(name)
                .and_then(clap::Command::get_about)
                .map(ToString::to_string)
                .unwrap_or_default();
            let _ = writeln!(verbs, "  {literal}{name:width$}{literal:#}  {about}");
        }
        verbs.push('\n');
    }
    let globals: Vec<clap::Arg> = command
        .get_arguments()
        .filter(|argument| argument.is_global_set())
        .map(|argument| argument.clone().hide(true))
        .collect();
    command
        .mut_subcommands(|verb| {
            let after = match verb.get_after_help() {
                Some(after) => format!("{after}\n\n{OPTIONS}"),
                None => OPTIONS.to_owned(),
            };
            verb.args(&globals).after_help(after)
        })
        .help_template(format!(
            "{{about}}\n\n{{usage-heading}} {{usage}}\n\n{verbs}{header}Options:{header:#}\n\
             {{options}}{{after-help}}"
        ))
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
    // `COMPLETE=<shell> locket` prints the shell's completion script; a shell that sources it
    // runs locket with `COMPLETE` set to complete a line.
    CompleteEnv::with_factory(command).complete();
    let arguments = parse(std::env::args_os()).unwrap_or_else(|error| error.exit());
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
            anstream::eprintln!("{} {error:?}", Error);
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
        Command::Status { watch, long } => status::run(settings, watch, long).await?,
        Command::Ssh { host, command } => match ssh::run(settings, host, &command)? {},
        Command::Log { topic, follow } => read::run(settings, topic, follow).await?,
        Command::Build { host } => build::run(settings, &host).await?,
        Command::Seal { path, from } => seal::run(settings, &path, from.as_ref())?,
        Command::Seed => seed::run(settings)?,
        Command::Proxy { host } => ssh::proxy(settings, &host).await?,
        #[cfg(target_os = "linux")]
        Command::Daemon(command) => command.run().await?,
        #[cfg(target_os = "macos")]
        Command::Daemon(daemon::Command::Daemon(arguments)) => {
            darwin::serve(settings, arguments).await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Returns whether `error` is standard output's reader leaving, as `locket log | head` does.
fn is_broken_pipe(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &[&str]) -> Result<Arguments, clap::Error> {
        super::parse(std::iter::once("locket").chain(line.iter().copied()))
    }

    fn command(line: &[&str]) -> Command {
        parse(line).expect("the line parses").command
    }

    // Each verb the help can list is in one group, and each grouped verb exists.
    #[test]
    fn groups_hold_each_listed_verb_once() {
        let mut grouped: Vec<&str> = GROUPS
            .iter()
            .flat_map(|(_, verbs)| verbs.iter().copied())
            .collect();
        grouped.sort_unstable();
        let command = super::command();
        let mut listed: Vec<&str> = command
            .get_subcommands()
            .filter(|verb| !verb.is_hide_set())
            .map(clap::Command::get_name)
            .collect();
        listed.sort_unstable();
        assert_eq!(grouped, listed);
    }

    // A verb takes each option of every verb, before or after its name, and its help lists its own.
    #[test]
    fn verb_takes_the_options_of_every_verb() {
        let before = parse(&[
            "-C",
            "/infrastructure",
            "--cluster",
            "development",
            "status",
        ])
        .expect("before");
        let after = parse(&[
            "status",
            "-C",
            "/infrastructure",
            "--cluster",
            "development",
        ])
        .expect("after");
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
        assert!(
            help.contains("--follow") && !help.contains("--seed"),
            "{help}"
        );
    }

    #[test]
    fn command_line_is_well_formed() {
        super::command().debug_assert();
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
        assert!(matches!(
            command(&["status"]),
            Command::Status {
                watch: false,
                long: false
            }
        ));
        assert!(matches!(
            command(&["status", "--watch", "--long"]),
            Command::Status {
                watch: true,
                long: true
            }
        ));
        for refused in [
            &["apply", "--yes"][..],
            &["apply", "--dry-run"],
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
        assert!(
            refused.to_string().contains("invalid input name"),
            "{refused}"
        );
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
            (target.user.as_deref(), target.host.as_str()),
            (None, "dev-3")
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
            (target.user.as_deref(), target.host.as_str()),
            (Some("root"), "dev-3")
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
        let Command::Seal { path, from } = command(&["seal", "users/dyl/home/.netrc.secret"])
        else {
            panic!("expected seal");
        };
        assert_eq!(path.to_string(), "users/dyl/home/.netrc.secret");
        assert_eq!(from, None);
        assert!(parse(&["seal", "users/dyl/.netrc"]).is_err());
        let Command::Seal { from, .. } = command(&[
            "seal",
            "users/dyl/home/.netrc.secret",
            "--from",
            "modules/net/home/.netrc.secret",
        ]) else {
            panic!("expected seal");
        };
        assert_eq!(
            from.map(|from| from.to_string()).as_deref(),
            Some("modules/net/home/.netrc.secret")
        );
        assert!(parse(&["seal", "users/dyl/home/.netrc.secret", "--from", "x"]).is_err());
    }

    #[test]
    fn proxy_takes_a_host_name() {
        let Command::Proxy { host } = command(&["proxy", "dev-3"]) else {
            panic!("expected proxy");
        };
        assert_eq!(host.as_str(), "dev-3");
        assert!(parse(&["proxy"]).is_err());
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

    #[test]
    fn seed_takes_nothing() {
        assert!(matches!(command(&["seed"]), Command::Seed));
        assert!(parse(&["seed", "new"]).is_err());
    }
}
