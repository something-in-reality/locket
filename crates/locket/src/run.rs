//! Sessions on a host, by `ssh` over the network of the locket.

use std::{
    env, fs,
    process::{ExitCode, exit},
};

use anyhow::{Context, Result, anyhow};
use locket_core::{HostName, SecretKey, derive_key};
use locket_net::{Net, Protocol, Public};
use ssh_agent_lib::{
    agent::{Session, listen},
    async_trait,
    error::AgentError,
    proto::{Identity, SignRequest},
};
use ssh_key::{
    Algorithm, Signature,
    public::{Ed25519PublicKey, KeyData},
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncWriteExt, copy, split, stdin, stdout},
    net::UnixListener,
    process::Command,
};

use crate::key;

/// Set for the process that `ssh` starts to connect to the host.
const PROXY: &str = "LOCKET_PROXY";

/// The configuration of `ssh` with which this process and those that it starts reach the hosts.
///
/// It contains an agent with the key of the locket, which `ssh` uses for the hosts only. Both end with
/// this value.
pub(crate) struct Ssh {
    directory: TempDir,
}

impl Ssh {
    /// Writes the configuration, and starts the agent.
    // r[ssh.scope]
    pub(crate) fn new() -> Result<Self> {
        let ssh = Self { directory: tempfile::tempdir()? };
        let agent = ssh.directory.path().join("agent");
        let program = env::current_exe()?.display().to_string().replace('%', "%%");
        // The connection has authenticated the host. The name of a host has no dot.
        let config = format!(
            "Host *.*
               Include ~/.ssh/config
               Include /etc/ssh/ssh_config
             Host !*.* *
               ProxyCommand env {PROXY}=1 '{program}' run %h
               IdentityAgent {}
               StrictHostKeyChecking no
               UserKnownHostsFile /dev/null
               LogLevel ERROR
            ",
            agent.display()
        );
        fs::write(ssh.directory.path().join("config"), config)?;
        tokio::spawn(listen(UnixListener::bind(agent)?, Agent));
        Ok(ssh)
    }

    /// Returns the arguments with which `ssh` uses the configuration.
    pub(crate) fn arguments(&self) -> String {
        format!("-F {}", self.directory.path().join("config").display())
    }
}

/// An SSH agent with the key of the locket.
#[derive(Clone)]
struct Agent;

#[async_trait]
impl Session for Agent {
    async fn request_identities(&mut self) -> Result<Vec<Identity>, AgentError> {
        let key = key::locket().map_err(|error| AgentError::Other(error.into()))?;
        let key = KeyData::from(Ed25519PublicKey(*key.public().as_bytes()));
        Ok(vec![Identity { credential: key.into(), comment: "locket".into() }])
    }

    async fn sign(&mut self, request: SignRequest) -> Result<Signature, AgentError> {
        let key = key::locket().map_err(|error| AgentError::Other(error.into()))?;
        let signature = key.sign(&request.data).to_bytes();
        Signature::new(Algorithm::Ed25519, signature).map_err(AgentError::other)
    }
}

/// Runs `command` or a shell at `<host>` or `<user>@<host>`, and returns its exit code.
///
/// `ssh` starts this program again, to connect to the host.
pub(crate) async fn run(destination: &str, command: &[String]) -> Result<ExitCode> {
    let locket = key::locket()?;
    let host = destination.rsplit('@').next().unwrap_or_default().parse()?;
    if env::var_os(PROXY).is_some() {
        connect(&locket, &host).await?;
        // The end of `main` would wait for the standard input.
        exit(0);
    }
    let ssh = Ssh::new()?;
    let mut session = Command::new("ssh");
    session.args(ssh.arguments().split(' ')).args(["--", destination]).args(command);
    let status = session.status().await.context("`ssh`")?;
    Ok(status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(255).into())
}

/// Connects the standard input and output to a login at the host, until the host ends it.
async fn connect(locket: &SecretKey, host: &HostName) -> Result<()> {
    let net = Net::locket(locket.clone(), Public).await?;
    let login = net.stream(derive_key(locket, &host.to_string()).public(), Protocol::Login).await;
    let login =
        login.map_err(|_| anyhow!("can't connect to `{host}`: see `locket log connected`"))?;
    let (mut from, mut to) = split(login);
    tokio::spawn(async move {
        copy(&mut stdin(), &mut to).await?;
        // The input also ends when `ssh` is killed. The host then ends the login.
        to.shutdown().await
    });
    let mut output = stdout();
    copy(&mut from, &mut output).await?;
    Ok(output.flush().await?)
}
