//! The ClientHello parser, as the fuzz target `hello` runs it, and the readers of a client's
//! messages to the proxy for host software, as the fuzz target `proxy` runs them. Only
//! cargo-fuzz sets `cfg(fuzzing)`.

use locket::schema::Hostname;
use locket::schema::edge::Destination;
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

/// The proxy's answer to a client whose message it refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused(crate::proxy::Answer);

/// The user and password a client presents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials(crate::proxy::Credentials);

/// An HTTP `CONNECT` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connect(crate::proxy::Connect);

/// What a reader of a client's message returns: `Ok(None)` while the bytes are the start of the
/// message, and the message and its length once they hold it.
pub type Read<T> = Result<Option<(T, usize)>, Refused>;

/// Returns `read` with its message as `message` returns it.
fn read<T, U>(read: crate::proxy::Read<T>, message: fn(T) -> U) -> Read<U> {
    let read = read.map_err(Refused)?;
    Ok(read.map(|(read, used)| (message(read), used)))
}

/// Reads a SOCKS5 greeting, and whether it offers a username and password.
pub fn greeting(bytes: &[u8]) -> Read<bool> {
    read(crate::proxy::greeting(bytes), |offered| offered)
}

/// Reads a SOCKS5 username and password.
pub fn credentials(bytes: &[u8]) -> Read<Credentials> {
    read(crate::proxy::credentials(bytes), Credentials)
}

/// Reads a SOCKS5 request's destination.
pub fn request(bytes: &[u8]) -> Read<Destination> {
    read(crate::proxy::request(bytes), |destination| destination)
}

/// Reads the head of an HTTP `CONNECT` request.
pub fn connect(bytes: &[u8]) -> Read<Connect> {
    read(crate::proxy::connect(bytes), Connect)
}
