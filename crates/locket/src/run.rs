//! Sessions on a host, by `ssh` over the network of the locket.

use std::{
    env,
    process::{ExitCode, Stdio, exit},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use locket_core::{HostName, SecretKey, derive_key};
use locket_net::{Net, Protocol, Public};
use ssh_key::{LineEnding, PrivateKey, private::Ed25519Keypair};
use tokio::{
    io::{AsyncWriteExt, copy, split, stdin, stdout},
    process::Command,
    time::sleep,
};

use crate::key;

/// Set for the process that `ssh` starts to connect to the host.
const PROXY: &str = "LOCKET_PROXY";

/// Runs `command` or a shell at `<host>` or `<user>@<host>`, and returns its exit code.
///
/// `ssh` starts this program again, to connect to the host. The key of the locket is the key of the
/// session. It is in the memory of an agent that ends with this process.
pub(crate) async fn run(destination: &str, command: &[String]) -> Result<ExitCode> {
    let locket = key::locket()?;
    let host = destination.rsplit('@').next().unwrap_or_default().parse()?;
    if env::var_os(PROXY).is_some() {
        connect(&locket, &host).await?;
        // The end of `main` would wait for the standard input.
        exit(0);
    }
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("agent");
    let mut agent = Command::new("ssh-agent");
    agent.arg("-D").arg("-a").arg(&socket).stdout(Stdio::null()).kill_on_drop(true);
    let mut agent = agent.spawn().context("`ssh-agent`")?;
    while !socket.exists() {
        ensure!(agent.try_wait()?.is_none(), "`ssh-agent` has ended");
        sleep(Duration::from_millis(5)).await;
    }
    let session = PrivateKey::from(Ed25519Keypair::from_seed(&locket.to_bytes()));
    let session = session.to_openssh(LineEnding::LF)?;
    let mut add = Command::new("ssh-add");
    // Only the login needs the key.
    add.args(["-q", "-t", "120", "-"]).env("SSH_AUTH_SOCK", &socket).stdin(Stdio::piped());
    let mut add = add.spawn()?;
    add.stdin.take().context("the input is a pipe")?.write_all(session.as_bytes()).await?;
    ensure!(add.wait().await?.success(), "`ssh-agent` does not accept the key");

    let program = env::current_exe()?.display().to_string().replace('%', "%%");
    // The connection has authenticated the host.
    let options =
        "-F none -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR";
    let mut ssh = Command::new("ssh");
    ssh.args(options.split(' ')).env(PROXY, "1");
    ssh.arg("-o").arg(format!("IdentityAgent={}", socket.display()));
    ssh.arg("-o").arg(format!("ProxyCommand='{program}' run {host}"));
    let status = ssh.args(["--", destination]).args(command).status().await.context("`ssh`")?;
    Ok(status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(255).into())
}

/// Connects the standard input and output to a login at the host, until the host ends it.
async fn connect(locket: &SecretKey, host: &HostName) -> Result<()> {
    let net = Net::locket(locket.clone(), Public).await?;
    let login = net.stream(derive_key(locket, &host.to_string()).public(), Protocol::Login).await;
    let login =
        login.map_err(|_| anyhow!("can't connect to `{host}`: see `locket log connected`"))?;
    let (mut from, mut to) = split(login);
    tokio::spawn(async move { copy(&mut stdin(), &mut to).await });
    let mut output = stdout();
    copy(&mut from, &mut output).await?;
    Ok(output.flush().await?)
}
