//! The first message of a TLS connection, read without answering it, by which the proxy routes the
//! connection.

use std::io;

use locket::schema::Hostname;
use rustls::server::Acceptor;
use tokio::io::{AsyncRead, AsyncReadExt as _};

/// The protocol that a CA offers to validate a TLS-ALPN-01 challenge (RFC 8737).
pub(crate) const ACME_TLS: &[u8] = b"acme-tls/1";

/// The most bytes read before a ClientHello is complete.
const LONGEST: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hello {
    /// The server name, lowercase, if it names one.
    pub(crate) name: Option<Hostname>,
    /// Each protocol that the client offers through ALPN.
    pub(crate) protocols: Vec<Vec<u8>>,
    /// The bytes read, which begin the connection.
    pub(crate) read: Vec<u8>,
}

impl Hello {
    /// Returns whether the client is a CA that validates a challenge.
    pub(crate) fn challenge(&self) -> bool {
        self.protocols.iter().any(|protocol| protocol == ACME_TLS)
    }
}

/// Reads the ClientHello at the start of `io`, and returns it with the bytes read, which the caller replays
/// to whoever serves the connection.
pub(crate) async fn read<T: AsyncRead + Unpin>(io: &mut T) -> io::Result<Hello> {
    let mut acceptor = Acceptor::default();
    let mut read = Vec::new();
    let mut chunk = vec![0; 4096];
    loop {
        let length = io.read(&mut chunk).await?;
        if length == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let bytes = &chunk[..length];
        read.extend_from_slice(bytes);
        if read.len() > LONGEST {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ClientHello longer than 64 KiB",
            ));
        }
        acceptor.read_tls(&mut &bytes[..])?;
        match acceptor.accept() {
            Ok(None) => {}
            Ok(Some(accepted)) => {
                let hello = accepted.client_hello();
                let name = hello.server_name().map(str::to_ascii_lowercase);
                let protocols = hello.alpn().into_iter().flatten().map(<[u8]>::to_vec);
                return Ok(Hello {
                    name: name.and_then(|name| name.parse().ok()),
                    protocols: protocols.collect(),
                    read,
                });
            }
            Err((error, _)) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustls::pki_types::ServerName;
    use rustls::{ClientConfig, ClientConnection, RootCertStore};

    use super::*;

    /// Returns the bytes of a ClientHello for `name` that offers `protocols`.
    fn client_hello(name: &'static str, protocols: &[&[u8]]) -> Vec<u8> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("the default versions")
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth();
        config.alpn_protocols = protocols.iter().map(|protocol| protocol.to_vec()).collect();
        let name = ServerName::try_from(name).expect("a server name");
        let mut client = ClientConnection::new(Arc::new(config), name).expect("a client");
        let mut hello = Vec::new();
        client.write_tls(&mut hello).expect("a ClientHello");
        hello
    }

    /// Reads `bytes` as a connection, one byte at a time.
    fn hello_of(bytes: &[u8]) -> Result<Hello, io::ErrorKind> {
        let mut io = tokio::io::BufReader::with_capacity(1, bytes);
        futures::executor::block_on(read(&mut io)).map_err(|error| error.kind())
    }

    #[test]
    fn a_hello_names_its_server_and_protocols_and_keeps_its_bytes() {
        let bytes = client_hello("Example.ORG", &[b"h2", b"http/1.1"]);
        let hello = Hello {
            name: Some(Hostname::from_static("example.org")),
            protocols: vec![b"h2".to_vec(), b"http/1.1".to_vec()],
            read: bytes.clone(),
        };
        assert_eq!(hello_of(&bytes), Ok(hello));
    }

    #[test]
    fn bytes_that_are_no_hello_are_refused() {
        let refused = hello_of(b"GET / HTTP/1.1\r\n\r\n");
        assert_eq!(refused, Err(io::ErrorKind::InvalidData));
        let cut = client_hello("example.org", &[]);
        let ended = hello_of(&cut[..cut.len() / 2]);
        assert_eq!(ended, Err(io::ErrorKind::UnexpectedEof));
    }
}
