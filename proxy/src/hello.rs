//! The first message of a TLS connection, read without answering it: the server name and the
//! protocols the client offers, by which the proxy routes the connection.

use std::io;

use locket::schema::Hostname;
use rustls::server::Acceptor;
use tokio::io::{AsyncRead, AsyncReadExt as _};

/// The protocol a client offers to answer an ACME TLS-ALPN-01 challenge (RFC 8737).
pub(crate) const ACME_TLS: &[u8] = b"acme-tls/1";

/// The most bytes read before a ClientHello is complete.
const LONGEST: usize = 64 * 1024;

/// What a ClientHello asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hello {
    /// The server name, lowercase, if it names one.
    pub(crate) name: Option<Hostname>,
    /// Each protocol the client offers through ALPN.
    pub(crate) protocols: Vec<Vec<u8>>,
    /// The bytes read, which begin the connection.
    pub(crate) read: Vec<u8>,
}

impl Hello {
    /// Returns whether the client answers an ACME challenge: it offers [`ACME_TLS`].
    pub(crate) fn challenge(&self) -> bool {
        self.protocols.iter().any(|protocol| protocol == ACME_TLS)
    }
}

/// Reads the ClientHello at the start of `io`, and returns it with the bytes read, which the
/// caller replays to whoever serves the connection.
///
/// # Errors
///
/// Returns [`io::ErrorKind::UnexpectedEof`] if the connection ends first, and
/// [`io::ErrorKind::InvalidData`] if the bytes are no ClientHello or it is longer than 64 KiB.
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
pub(crate) mod tests {
    use super::*;

    /// Returns the bytes of a ClientHello for `name` that offers `protocols`, as rustls's client
    /// writes it.
    pub(crate) fn client_hello(name: &str, protocols: &[&[u8]]) -> Vec<u8> {
        use rustls::pki_types::ServerName;
        let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("the default versions")
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        config.alpn_protocols = protocols.iter().map(|protocol| protocol.to_vec()).collect();
        let name = ServerName::try_from(name.to_owned()).expect("a server name");
        let mut client =
            rustls::ClientConnection::new(std::sync::Arc::new(config), name).expect("a client");
        let mut hello = Vec::new();
        client.write_tls(&mut hello).expect("a ClientHello");
        hello
    }

    /// Reads `bytes` as a connection, one byte at a time.
    fn hello_of(bytes: &[u8]) -> io::Result<Hello> {
        let mut io = tokio::io::BufReader::with_capacity(1, bytes);
        futures::executor::block_on(read(&mut io))
    }

    #[test]
    fn a_hello_names_its_server_and_protocols_and_keeps_its_bytes() {
        let bytes = client_hello("Example.ORG", &[b"h2", b"http/1.1"]);
        let hello = hello_of(&bytes).expect("a ClientHello");
        assert_eq!(hello.name, Some(Hostname::from_static("example.org")));
        assert_eq!(hello.protocols, [b"h2".to_vec(), b"http/1.1".to_vec()]);
        assert_eq!(hello.read, bytes);
        assert!(!hello.challenge());
    }

    #[test]
    fn a_hello_that_offers_acme_tls_answers_a_challenge() {
        let hello = hello_of(&client_hello("example.org", &[ACME_TLS])).expect("a ClientHello");
        assert!(hello.challenge());
    }

    #[test]
    fn bytes_that_are_no_hello_are_refused() {
        let refused = hello_of(b"GET / HTTP/1.1\r\n\r\n");
        assert_eq!(
            refused.map_err(|error| error.kind()).err(),
            Some(io::ErrorKind::InvalidData)
        );
        let cut = client_hello("example.org", &[]);
        let ended = hello_of(&cut[..cut.len() / 2]);
        assert_eq!(
            ended.map_err(|error| error.kind()).err(),
            Some(io::ErrorKind::UnexpectedEof)
        );
    }
}
