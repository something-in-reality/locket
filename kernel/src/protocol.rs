//! [`Protocol`]: a protocol a native component serves on the kernel's endpoint, and the
//! opening that admits each stream of it.
//!
//! A stream of a native protocol begins with its opening: the component that opens it, which the
//! receiving kernel names with the peer's host as the principal, and admits as a request on the
//! protocol's package to the component that serves it ([`Declaration::admits`]). The receiving
//! kernel answers the opening with its verdict, and the bytes after it are the protocol's own.
//!
//! [`Declaration::admits`]: locket::declaration::Declaration::admits

use std::sync::Arc;

use futures::future::BoxFuture;
use locket::{Error, Principal, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::wire::Stream;

/// The longest opening or verdict, in bytes.
const LONGEST: u32 = 1 << 12;

/// A protocol a native component serves on the kernel's endpoint.
///
/// A closure from the principal and the stream to a future is one.
pub trait Protocol: Send + Sync + 'static {
    /// Serves `stream`, which `principal` opened and the kernel admitted.
    fn serve(&self, principal: Principal, stream: Stream) -> BoxFuture<'static, ()>;
}

impl<F, R> Protocol for F
where
    F: Fn(Principal, Stream) -> R + Send + Sync + 'static,
    R: Future<Output = ()> + Send + 'static,
{
    fn serve(&self, principal: Principal, stream: Stream) -> BoxFuture<'static, ()> {
        Box::pin(self(principal, stream))
    }
}

/// A native protocol as the kernel serves it.
#[derive(Clone)]
pub(crate) struct Served {
    /// The native component that serves it.
    pub(crate) component: String,
    /// The package a stream of it is admitted on.
    pub(crate) package: String,
    pub(crate) protocol: Arc<dyn Protocol>,
}

/// The opening of a stream: who opens it.
#[derive(Debug, Serialize, Deserialize)]
struct Opening {
    /// The component that opens it, on the opening kernel's host.
    component: String,
}

/// Writes the opening of a stream `component` opens, and returns once the peer admits it.
///
/// # Errors
///
/// Returns the peer's refusal, and [`Error::Retry`] where the stream fails.
pub(crate) async fn open(stream: &mut Stream, component: &str) -> Result<()> {
    let opening = Opening {
        component: component.to_owned(),
    };
    write(stream, &locket::encode(&opening)).await?;
    let verdict = read(stream).await?;
    locket::decode::<Result<()>>(&verdict)?
}

/// Returns the component that opens `stream`.
///
/// # Errors
///
/// Returns [`Error::Reject`] where the stream does not begin with an opening.
pub(crate) async fn opening(stream: &mut Stream) -> Result<String> {
    let opening: Opening = locket::decode(&read(stream).await?)?;
    Ok(opening.component)
}

/// Writes the kernel's `verdict` on an opening.
///
/// # Errors
///
/// Returns [`Error::Retry`] where the stream fails.
pub(crate) async fn answer(stream: &mut Stream, verdict: &Result<()>) -> Result<()> {
    write(stream, &locket::encode(verdict)).await
}

/// Writes `bytes` with their length, as four bytes big-endian, before them.
async fn write(stream: &mut Stream, bytes: &[u8]) -> Result<()> {
    let length = u32::try_from(bytes.len()).map_err(|_| broken("an opening too long"))?;
    stream.send.write_all(&length.to_be_bytes()).await.map_err(broken)?;
    stream.send.write_all(bytes).await.map_err(broken)?;
    stream.send.flush().await.map_err(broken)
}

/// Reads bytes [`write`] wrote.
async fn read(stream: &mut Stream) -> Result<Vec<u8>> {
    let length = stream.recv.read_u32().await.map_err(broken)?;
    if length > LONGEST {
        return Err(Error::Reject(format!("an opening of {length} bytes")));
    }
    let mut bytes = vec![0; length as usize];
    stream.recv.read_exact(&mut bytes).await.map_err(broken)?;
    Ok(bytes)
}

/// Returns the error of a stream that failed.
fn broken(error: impl std::fmt::Display) -> Error {
    Error::Retry(format!("stream failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // An opening reads as written, and the verdict written on it reaches the opener.
    #[tokio::test]
    async fn an_opening_reads_as_written_and_takes_its_verdict() {
        let (mut opener, mut server) = Stream::pair(1 << 10);
        let serving = tokio::spawn(async move {
            let component = opening(&mut server).await;
            let refused = Err(Error::Reject("no route".into()));
            answer(&mut server, &refused).await.expect("the verdict is written");
            component
        });
        let opened = open(&mut opener, "locket").await;
        assert_eq!(opened, Err(Error::Reject("no route".into())));
        let component = serving.await.expect("the server ends");
        assert_eq!(component, Ok("locket".to_owned()));
    }
}
