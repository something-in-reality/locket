//! The ClientHello parser, as the fuzz target `hello` runs it. Only cargo-fuzz sets
//! `cfg(fuzzing)`.

use locket::schema::Hostname;
use tokio::io::AsyncRead;

/// What a ClientHello asks for, with the bytes read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello(crate::hello::Hello);

impl Hello {
    /// Reads the ClientHello at the start of `io`, or returns `None` if `io` ends first or its
    /// bytes are no ClientHello.
    pub async fn read<T: AsyncRead + Unpin>(io: &mut T) -> Option<Hello> {
        crate::hello::read(io).await.ok().map(Hello)
    }

    /// Returns the server name, if the ClientHello names one.
    pub fn name(&self) -> Option<&Hostname> {
        self.0.name.as_ref()
    }

    /// Returns each protocol the client offers through ALPN.
    pub fn protocols(&self) -> &[Vec<u8>] {
        &self.0.protocols
    }

    /// Returns the bytes read, which begin the connection.
    pub fn bytes(&self) -> &[u8] {
        &self.0.read
    }
}
