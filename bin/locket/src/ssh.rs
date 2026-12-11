//! `ssh`: a shell on a host, through the host's `ssh`, which runs `sshd -i` per session.
//!
//! The operator's kernel runs no component and keeps its blob store in memory; it reaches the
//! host at the endpoint id the key derives for the host's name, and reads no log. The session's
//! keys derive from the key, so no client file is written. The session attaches the process's
//! own terminal.

use std::collections::BTreeMap;
use std::io;

use anyhow::{Context as _, Result, anyhow};
use bytes::Bytes;
use futures::TryStreamExt as _;
use futures::stream::BoxStream;
use kernel::Message;
use schema::ssh::Open;
use schema::{Name, native};
use tokio_util::io::{ReaderStream, StreamReader};

use crate::operator::{Operator, Within};
use crate::{Exit, HostRef, Machine, key};

/// The bytes the session's input holds before its writer waits.
const BUFFER: usize = 64 * 1024;

/// Opens a shell, or runs `argv`, on the host `target` names, `[USER@][LOCKET/]HOST`, of the
/// locket `within` reaches from `machine`, as the user it names or else the machine's; returns
/// the session's exit status. The operator's kernel sends the host's `ssh` the request [`Open`],
/// and SSH is spoken over the stream it answers.
///
/// # Errors
///
/// Returns an error where `target` is no host, and the errors of the key, the kernel, the request
/// and the session.
pub(crate) async fn ssh(
    machine: &Machine,
    within: &Within,
    target: &str,
    argv: &[String],
) -> Result<Exit> {
    let (user, host) = match target.split_once('@') {
        Some((user, host)) if !user.is_empty() => (user.to_owned(), host),
        Some(_) => return Err(anyhow!("invalid target: missing user before `@`")),
        None => {
            let user = machine.user.clone();
            let user = user.context("no user named and `$USER` is not set")?;
            (user, target)
        }
    };
    let host: HostRef = host
        .parse()
        .with_context(|| format!("invalid host `{host}`"))?;
    let root = key::read(machine)?;
    let address = within.address(machine, host.locket.as_ref()).await?;
    let operator = Operator::new(&root, address, machine);
    let host = host.host;
    let keys = ::ssh::ClientKeys::new(&operator.seed(), &host);
    let kernel = operator.kernel(BTreeMap::new()).await?;
    let (input, writer) = tokio::io::simplex(BUFFER);
    let input: BoxStream<'static, schema::Result<Bytes>> =
        Box::pin(ReaderStream::new(input).map_err(|error| schema::Error::Retry(error.to_string())));
    let message = Message {
        value: Open,
        streams: vec![input],
    };
    let (sender, ssh) = (
        Name::from_static(native::KERNEL),
        Name::from_static(native::SSH),
    );
    let response = kernel
        .request::<Open>(&sender, Some(&host), &ssh, message)
        .await
        .map_err(|error| anyhow!(error).context(format!("failed to reach `{host}`")))?;
    let output = response
        .streams
        .into_iter()
        .next()
        .context("the session has no output")?;
    let output = StreamReader::new(output.map_err(io::Error::other));
    let stream = tokio::io::join(output, writer);
    let session = ::ssh::Session::connect(stream, &keys, &user).await?;
    let exit = session.attach(argv).await?;
    session.close().await?;
    kernel.stop().await;
    Ok(Exit::Remote(exit.code()))
}
