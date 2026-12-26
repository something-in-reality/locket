//! The command `locket`, which deploys hosts and apps from one Nix configuration.

mod deploy;
mod diff;
mod events;
mod key;
mod nix;
mod run;

use std::{fs, io::Read, path::PathBuf, process::ExitCode};

use anyhow::{Context, Result};
use clap::Parser;
use locket_core::{AppName, Encrypted, HostName};

/// The files of a new app, which are those of `example/comments`.
const APP: [(&str, &str); 5] = [
    ("Cargo.lock", include_str!("../../../example/comments/Cargo.lock")),
    ("Cargo.toml", include_str!("../../../example/comments/Cargo.toml")),
    ("flake.nix", include_str!("../../../example/comments/flake.nix")),
    ("src/lib.rs", include_str!("../../../example/comments/src/lib.rs")),
    ("wit/comments.wit", include_str!("../../../example/comments/wit/comments.wit")),
];

/// Deploys hosts and apps from one Nix configuration
#[derive(Parser)]
#[command(version, override_help = include_str!("help.txt"), disable_help_subcommand = true)]
enum Command {
    /// Build the configuration in this directory, and deploy it
    ///
    /// Prints the outcome of each host. The deployment continues if this command is interrupted.
    Deploy,
    /// Print what a deployment would change
    Diff,
    /// Update the inputs of the flake, or one of them, such as an app
    Update { input: Option<String> },
    /// Encrypt the standard input into the file PATH
    ///
    /// `modules/mail/relay.secret` is `/run/secrets/mail/relay` on the hosts with the module `mail`,
    /// and `apps/alerts/resend.secret` is the token of the account `resend` of the app `alerts`.
    Seal { path: PathBuf },
    /// Decrypt the file PATH to the standard output
    Read { path: PathBuf },
    /// Print the current value of each key, or follow all events of one key
    ///
    /// KEY is a key or its first parts, such as `switched/server` or `switched`.
    Log { key: Option<String> },
    /// Print the root key, or the credential of a host
    ///
    /// The root key is 24 words in the file `locket/root.key` of the configuration directory, which
    /// is `~/.config` if `XDG_CONFIG_HOME` is not set. This command makes the root key if there is
    /// none. To restore it, write the words to this file.
    Key { host: Option<HostName> },
    /// Create an app in a new directory
    New {
        #[arg(value_parser = ["app"])]
        kind: String,
        name: AppName,
    },
    /// Open a shell on a host, or run a command there
    ///
    /// HOST is `<host>` or `<user>@<host>`.
    Run {
        host: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    execute(Command::parse()).await.unwrap_or_else(|error| {
        eprintln!("error: {error:#}");
        ExitCode::FAILURE
    })
}

async fn execute(command: Command) -> Result<ExitCode> {
    match command {
        Command::Deploy => return deploy::open().await?.deploy().await,
        Command::Diff => deploy::open().await?.diff().await?,
        Command::Update { input } => {
            nix::run(["flake", "update"].into_iter().chain(input.as_deref())).await?;
        }
        Command::Seal { path } => {
            let locket = key::locket()?;
            let mut secret = Vec::new();
            std::io::stdin().read_to_end(&mut secret)?;
            let secret = format!("{}\n", Encrypted::new(&secret, &locket));
            fs::write(&path, secret).with_context(|| format!("`{}`", path.display()))?;
            nix::track(&path).await;
        }
        Command::Read { path } => {
            let secret = key::unseal(&path, &path.display().to_string(), &key::locket()?)?;
            std::io::Write::write_all(&mut std::io::stdout(), &secret)?;
        }
        Command::Log { key } => events::print(key).await?,
        Command::Key { host: None } => println!("{}", key::root()?),
        Command::Key { host: Some(host) } => {
            println!("{}", key::credential(host, &nix::configuration().await?, &key::locket()?)?);
        }
        Command::New { name, .. } => {
            let directory = PathBuf::from(name.to_string());
            for folder in ["", "src", "wit"] {
                fs::create_dir(directory.join(folder)).with_context(|| format!("`{name}`"))?;
            }
            for (file, text) in APP {
                let text = text.replace("\"comments\"", &format!("\"{name}\""));
                fs::write(directory.join(file), text)?;
            }
            nix::track(&directory).await;
        }
        Command::Run { host, command } => return run::run(&host, &command).await,
    }
    Ok(ExitCode::SUCCESS)
}
