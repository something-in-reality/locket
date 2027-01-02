//! The command `locket`, which deploys hosts and apps from one Nix configuration, and the daemon
//! `locket host`, which runs on each host.

mod deploy;
mod diff;
mod events;
mod host;
mod key;
mod new;
mod nix;
mod process;
mod providers;
mod run;

use std::{
    env, fs, io,
    io::{IsTerminal, Read, Write},
    process::ExitCode,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use clap::Parser;
use locket_core::{AppName, Encrypted, HostName};
use tokio::{runtime::Runtime, select, signal::ctrl_c};
use tracing_subscriber::{filter::Targets, fmt::layer, prelude::*};

use crate::nix::Nix;

/// Deploys hosts and apps from one Nix configuration
#[derive(Parser)]
#[command(version, override_help = include_str!("help.txt"), disable_help_subcommand = true)]
enum Command {
    /// Create a locket in a new directory
    ///
    /// Its host is this machine, which also stores the log. The command makes the root key if there
    /// is none.
    New { name: String },
    /// Build the configuration in this directory, and deploy it
    ///
    /// Prints the outcome of each host. The deployment continues if this command is interrupted.
    Deploy {
        /// Delete RESOURCE, such as `repository/alice/notes`, which is not declared and remains
        #[arg(long = "delete", value_name = "RESOURCE")]
        deletes: Vec<String>,
    },
    /// Print what a deployment would change
    Diff,
    /// Update the inputs of the flake, or one of them, such as an app
    Update { input: Option<String> },
    /// Print the current value of each key, or follow all events of one key
    ///
    /// KEY is a key or its first parts, such as `switched/server` or `switched`.
    Log { key: Option<String> },
    /// Open a shell on a host, or run a command there
    ///
    /// HOST is `<host>` or `<user>@<host>`.
    Run {
        host: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Create an app
    #[command(subcommand)]
    App(App),
    /// Encrypt and decrypt the secrets of modules and apps
    #[command(subcommand)]
    Secret(Secret),
    /// Print the root key, or the credential of a host
    ///
    /// The root key is 24 words in the file `locket/root.key` of the configuration directory, which
    /// is `~/.config` if `XDG_CONFIG_HOME` is not set. This command makes the root key if there is
    /// none. To restore it, write the words to this file.
    Key { host: Option<HostName> },
    /// Run the daemon of this host
    #[command(hide = true)]
    Host {
        #[command(subcommand)]
        task: Option<Task>,
    },
}

#[derive(clap::Subcommand)]
enum Task {
    /// Decrypt the secrets of SYSTEM, a store path or a link to one
    Secrets { system: String },
    /// Wait until the host is connected, and fail after SECONDS if it has to reboot
    Watch { seconds: u64 },
}

#[derive(clap::Subcommand)]
enum App {
    /// Create an app in a new directory
    New { name: AppName },
}

#[derive(clap::Subcommand)]
enum Secret {
    /// Encrypt a secret into the file PATH
    ///
    /// A terminal supplies one line, without its end, and any other standard input all of its bytes.
    ///
    /// `modules/mail/relay.secret` is `/run/secrets/mail/relay` on the hosts with the module `mail`,
    /// `users/alice/github.secret` is `/run/secrets/alice/github` on the hosts of `alice`,
    /// `apps/alerts/resend.secret` is the token of the account `resend` of the app `alerts`, and
    /// `accounts/github/token.secret` is the token with which Locket makes what is declared at GitHub.
    Seal { path: String },
    /// Print the secret of the file PATH
    ///
    /// A secret that the configuration generates has no file, and is printed for the PATH that it
    /// would have.
    Read { path: String },
}

fn main() -> ExitCode {
    let command = Command::parse();
    // `RUST_LOG=locket=info,iroh=debug` shows how machines connect.
    let default = if matches!(command, Command::Host { .. }) { "locket=info" } else { "off" };
    let targets = env::var("RUST_LOG").unwrap_or_else(|_| default.into()).parse::<Targets>();
    let messages = layer().without_time().with_writer(io::stderr);
    tracing_subscriber::registry().with(messages).with(targets.unwrap_or_default()).init();
    let runtime = Runtime::new().expect("a runtime");
    let result = runtime.block_on(async {
        select! {
            // A command that reads from the terminal ends before the next line is reached.
            biased;
            result = execute(command) => result,
            // Ends the processes that the command has started, and removes its directories.
            _ = ctrl_c() => Err(anyhow!("interrupted")),
        }
    });
    // The threads that still read from the standard input end with the process.
    runtime.shutdown_background();
    result.unwrap_or_else(|error| {
        eprintln!("error: {error:#}");
        ExitCode::FAILURE
    })
}

async fn execute(command: Command) -> Result<ExitCode> {
    match command {
        Command::New { name } => new::locket(&name).await?,
        Command::Deploy { deletes } => {
            return deploy::apply(false, &deletes).await?.deploy(&deletes).await;
        }
        Command::Diff => Box::pin(deploy::apply(true, &[]).await?.diff()).await?,
        Command::Update { input } => Nix::new()?.update(input).await?,
        Command::Log { key } => events::print(key).await?,
        Command::Run { host, command } => return run::run(&host, &command).await,
        Command::App(App::New { name }) => new::app(&name.to_string()).await?,
        Command::Secret(Secret::Seal { path }) => {
            let mut secret = Vec::new();
            if io::stdin().is_terminal() {
                secret = rpassword::prompt_password("secret: ")?.into();
            } else {
                io::stdin().read_to_end(&mut secret)?;
            }
            let secret = format!("{}\n", Encrypted::new(&secret, &key::locket()?));
            fs::write(&path, secret).with_context(|| format!("`{path}`"))?;
            // Nix ignores what Git does not track in a repository.
            drop(nix::git(&["add", "--intent-to-add", &path]).await);
        }
        Command::Secret(Secret::Read { path }) => {
            io::stdout().write_all(&key::read_secret(&path).await?)?;
        }
        Command::Key { host: None } => println!("{}", key::root()?),
        Command::Key { host: Some(host) } => {
            let configuration = Nix::new()?.configuration().await?;
            println!("{}", key::credential(host, &configuration, &key::locket()?)?);
        }
        Command::Host { task: None } => host::run().await?,
        Command::Host { task: Some(Task::Secrets { system }) } => host::secrets(&system).await?,
        Command::Host { task: Some(Task::Watch { seconds }) } => {
            host::watch(Duration::from_secs(seconds)).await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}
