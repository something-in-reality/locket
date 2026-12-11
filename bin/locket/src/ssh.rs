//! `ssh`: a shell on a host, through the host's `ssh`, which runs `sshd -i` per session.
//!
//! The operator's kernel runs no component and keeps its blob store in memory; it reaches the
//! host at the endpoint id the key derives for the host's name, and reads no log. The session's
//! keys derive from the key, so no client file is written.

use std::collections::BTreeMap;
use std::io;

use anyhow::{Context as _, Result, anyhow};
use bytes::Bytes;
use futures::TryStreamExt as _;
use futures::stream::BoxStream;
use futures::stream::MapErr;
use kernel::{Kernel, Message};
use schema::ssh::Open;
use schema::{Name, native};
use tokio::io::{SimplexStream, WriteHalf};
use tokio_util::io::{ReaderStream, StreamReader};

use crate::Operator;

/// The bytes the session's input holds before its writer waits.
const BUFFER: usize = 64 * 1024;

/// A stream to a host's sshd, which `ssh` speaks SSH over: what is written is sshd's standard
/// input, and what is read its standard output.
pub(crate) type Stream = tokio::io::Join<
    StreamReader<
        MapErr<BoxStream<'static, schema::Result<Bytes>>, fn(schema::Error) -> io::Error>,
        Bytes,
    >,
    WriteHalf<SimplexStream>,
>;

/// A host's sshd reached: the stream to it, the keys of its sshd and of the operator's session,
/// which the key derives, and the operator's kernel the stream is carried by, running while it
/// lives.
pub struct Connection {
    /// The stream.
    pub stream: Stream,
    keys: ::ssh::ClientKeys,
    kernel: Kernel,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("kernel", &self.kernel)
            .finish_non_exhaustive()
    }
}

/// Opens a stream to the sshd of the host `host` of the locket `operator` reaches: starts the
/// operator's kernel, and sends the host's `ssh` the request [`Open`].
///
/// # Errors
///
/// Returns the errors of the kernel and of the request.
pub async fn connect(operator: &Operator<'_>, host: &Name) -> Result<Connection> {
    let keys = ::ssh::ClientKeys::new(&operator.seed(), host);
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
        .request::<Open>(&sender, Some(host), &ssh, message)
        .await
        .map_err(|error| anyhow!(error).context(format!("failed to reach `{host}`")))?;
    let output = response
        .streams
        .into_iter()
        .next()
        .context("the session has no output")?;
    let unpiped: fn(schema::Error) -> io::Error = io::Error::other;
    let output = StreamReader::new(output.map_err(unpiped));
    Ok(Connection {
        stream: tokio::io::join(output, writer),
        keys,
        kernel,
    })
}

/// Opens a shell, or runs `argv`, on the host `host` as `user`, over [`connect`]'s stream, and
/// returns its exit code.
///
/// # Errors
///
/// Returns the errors of [`connect`] and of the session.
pub async fn ssh(operator: &Operator<'_>, host: &Name, user: &str, argv: &[String]) -> Result<u8> {
    let Connection {
        stream,
        keys,
        kernel,
    } = connect(operator, host).await?;
    let session = ::ssh::Session::connect(stream, &keys, user).await?;
    let exit = session.attach(argv).await?;
    session.close().await?;
    kernel.stop().await;
    Ok(exit.code())
}
