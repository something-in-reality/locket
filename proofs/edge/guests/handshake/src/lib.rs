//! TLS 1.3 handshakes in memory in the guest, on ring or rustls-rustcrypto.

use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection};

wit_bindgen::generate!({ path: "wit", world: "edge:handshake/guest" });

struct Handshake;

export!(Handshake);

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Guest for Handshake {
    fn handshakes(
        provider: String,
        count: u32,
        certificate: String,
        key: String,
        authority: String,
    ) -> Result<String, String> {
        #[allow(deprecated)]
        let provider: CryptoProvider = match provider.as_str() {
            "ring" => rustls::crypto::ring::default_provider(),
            "rustcrypto" => rustls_rustcrypto::provider(),
            other => return Err(format!("no provider `{other}`")),
        };
        let provider = Arc::new(provider);
        let chain = CertificateDer::pem_slice_iter(certificate.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).map_err(error)?;
        let server = ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(error)?
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .map_err(error)?;
        let mut roots = RootCertStore::empty();
        for certificate in CertificateDer::pem_slice_iter(authority.as_bytes()) {
            roots.add(certificate.map_err(error)?).map_err(error)?;
        }
        let mut client = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(error)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        client.resumption = rustls::client::Resumption::disabled();
        let (client, server) = (Arc::new(client), Arc::new(server));
        let mut suite = String::new();
        for _ in 0..count {
            let name = ServerName::try_from("site.example").map_err(error)?;
            let mut client = ClientConnection::new(Arc::clone(&client), name).map_err(error)?;
            let mut server = ServerConnection::new(Arc::clone(&server)).map_err(error)?;
            while client.is_handshaking() || server.is_handshaking() {
                let mut bytes = Vec::new();
                while client.wants_write() {
                    client.write_tls(&mut bytes).map_err(error)?;
                }
                server.read_tls(&mut bytes.as_slice()).map_err(error)?;
                server.process_new_packets().map_err(error)?;
                let mut bytes = Vec::new();
                while server.wants_write() {
                    server.write_tls(&mut bytes).map_err(error)?;
                }
                client.read_tls(&mut bytes.as_slice()).map_err(error)?;
                client.process_new_packets().map_err(error)?;
            }
            suite = format!(
                "{:?}",
                client.negotiated_cipher_suite().ok_or("no suite")?.suite()
            );
        }
        Ok(suite)
    }
}
