//! `ssh` opens a shell on a host through the host's `ssh` component, which runs `sshd -i` for
//! each session.
//!
//! The operator's kernel runs no components and keeps its blob store in memory. It connects to
//! the host at the endpoint id derived from the key for the host's name, and reads no log. The
//! session's keys are derived from the key, so no client file is written. The session attaches
//! to the terminal of the current process.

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

/// The number of bytes the session's input buffers before its writer waits.
const BUFFER: usize = 64 * 1024;

/// Opens a shell, or runs `argv`, on the host named by `target` (`[USER@][LOCKET/]HOST`) in the
/// locket that `within` reaches from `machine`. The session runs as the user named in `target`,
/// otherwise as the machine's user. Returns the session's exit status. The operator's kernel
/// sends the request [`Open`] to the host's `ssh`, and SSH runs over the stream in the response.
///
/// # Errors
///
/// Returns an error if `target` is not a host, or if reading the key, starting the kernel, the
/// request or the session fails.
pub(crate) async fn ssh(
    machine: &Machine,
    within: &Within,
    target: &str,
    argv: &[String],
) -> Result<Exit> {
    let (user, host) = match target.split_once('@') {
        Some((user, host)) if !user.is_empty() => (user.to_owned(), host),
        Some(_) => return Err(anyhow!("invalid target: missing user before `@`")),
        None => (machine.user.clone()?, target),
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
        .context("ssh session returned no output stream")?;
    let output = StreamReader::new(output.map_err(io::Error::other));
    let stream = tokio::io::join(output, writer);
    let session = ::ssh::Session::connect(stream, &keys, &user).await?;
    let exit = session.attach(argv).await?;
    session.close().await?;
    kernel.stop().await;
    Ok(Exit::Remote(exit.code()))
}
