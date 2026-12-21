//! `ssh` opens a shell on a host through the host's component that exports `locket:shell/shell`,
//! which runs `sshd -i` for each session.
//!
//! The operator's kernel runs no components. It connects to the host at the endpoint id derived
//! from the key for the host's name, asks it for its declaration to find that component, and
//! reads nothing from the database. The session's keys are derived from the key, so no client file
//! is written. The session attaches to the terminal of the current process.

use std::collections::BTreeMap;
use std::io;

use anyhow::{Context as _, Result, anyhow};
use bytes::Bytes;
use futures::TryStreamExt as _;
use futures::stream::BoxStream;
use kernel::Message;
use schema::declaration;
use schema::shell::Open;
use schema::{Request as _, native};
use tokio_util::io::{ReaderStream, StreamReader};

use crate::operator::{self, Operator, Within};
use crate::{Exit, Machine, Refusal, Target, key};

/// The number of bytes the session's input buffers before its writer waits.
const BUFFER: usize = 64 * 1024;

/// Opens a shell, or runs `argv`, on the host named by `target` in the locket that `within`
/// reaches from `machine`. The session runs as the user named in `target`, otherwise as the
/// machine's user. Returns the session's exit status. The operator's kernel sends the request
/// [`Open`] to the one component of the host that exports its interface, as the host's declaration
/// configures it, and SSH runs over the stream in the response.
///
/// # Errors
///
/// Returns an error if the host does not respond, has no declaration or one that this version
/// cannot read, such as one of a newer format, which the error names, or if not exactly one
/// component of its declaration exports [`Open`]'s interface ([`Refusal::Unexported`]); and if
/// reading the key, starting the kernel, the request or the session fails.
pub(crate) async fn ssh(
    machine: &Machine,
    within: &Within,
    target: &Target,
    argv: &[String],
) -> Result<Exit> {
    let user = match &target.user {
        Some(user) => user.clone(),
        None => machine.user.clone()?,
    };
    let root = key::read(machine)?;
    let address = within.address(machine, target.host.locket.as_ref()).await?;
    let operator = Operator::new(&root, address, machine);
    let host = &target.host.host;
    let kernel = operator.kernel(BTreeMap::new()).await?.kernel;
    let unreached = || format!("failed to reach `{host}`");
    let stored = operator::stored(&kernel, Some(host)).await;
    let stored = (stored.with_context(unreached)?)
        .with_context(|| format!("`{host}` has no declaration"))?;
    let declaration = (stored.open(&operator.seed().id()))
        .with_context(|| format!("failed to read the declaration of `{host}`"))?;
    let shell = declaration::exporter(&declaration.components, host, &Open::INTERFACE)
        .map_err(Refusal::from)?;
    let keys = ::ssh::ClientKeys::new(&operator.seed(), host, shell);
    let (input, writer) = tokio::io::simplex(BUFFER);
    let input: BoxStream<'static, schema::Result<Bytes>> =
        Box::pin(ReaderStream::new(input).map_err(|error| schema::Error::Retry(error.to_string())));
    let message = Message {
        value: Open,
        streams: vec![input],
    };
    let response = kernel
        .request::<Open>(&native::KERNEL, Some(host), shell, message)
        .await
        .map_err(|error| anyhow!(error).context(unreached()))?;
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
