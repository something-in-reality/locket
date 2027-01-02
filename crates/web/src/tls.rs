//! TLS: the certificates of the public names, and the connections at port 443.

use std::{io, path::Path, sync::Arc};

use futures::StreamExt;
use locket_core::Target;
use locket_net::Protocol;
use proxy_header::{ParseConfig, ProxiedAddress, ProxyHeader, io::ProxiedStream};
use rustls::{ServerConfig, crypto::aws_lc_rs::default_provider, server::Acceptor};
use rustls_acme::{AcmeConfig, ResolvesServerCertAcme, UseChallenge, caches::DirCache};
use tokio::{
    fs,
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy_bidirectional},
    time::{Instant, timeout_at},
};
use tokio_rustls::{LazyConfigAcceptor, StartHandshake};
use tokio_util::{either::Either, io::InspectReader, task::AbortOnDropHandle};

use crate::{
    Web,
    connection::{Ended, HEAD, serve},
    proxy::{Visitor, connect},
};

/// The directory of `security.acme` in NixOS with the answers to challenges.
const WEBROOT: &str = "/var/lib/acme/acme-challenge/.well-known/acme-challenge";

/// The certificate of a name. It is ordered, and renewed until this is dropped.
pub(crate) struct Certificate {
    /// The server side of TLS, which presents the certificate once it is issued.
    tls: Arc<ServerConfig>,
    order: Arc<ResolvesServerCertAcme>,
    _renewal: AbortOnDropHandle<()>,
}

impl Certificate {
    // r[certificate.renewed]
    fn new(name: String, order: AcmeConfig<io::Error>) -> Self {
        let mut events = order.challenge_type(UseChallenge::Http01).state();
        Self {
            tls: events.default_rustls_config(),
            order: events.resolver(),
            _renewal: AbortOnDropHandle::new(tokio::spawn(async move {
                while let Some(event) = events.next().await {
                    if let Err(error) = event {
                        tracing::warn!("no new certificate for `{name}`: {error}");
                    }
                }
            })),
        }
    }
}

/// Returns an order of the certificate `name` from Let's Encrypt.
pub(crate) fn lets_encrypt(name: &str) -> AcmeConfig<io::Error> {
    AcmeConfig::new_with_provider([name], Arc::new(default_provider()))
        .cache(DirCache::new("/var/lib/locket/certificates"))
        .directory_lets_encrypt(true)
}

impl Web {
    /// Keeps a certificate for each name that needs one. Each has its own order, so that a name
    /// without a DNS record does not delay another.
    pub(crate) async fn keep_certificates(&self, order: impl Fn(&str) -> AcmeConfig<io::Error>) {
        let mut state = self.state.clone();
        loop {
            let names = Self::names(&state.borrow_and_update());
            self.certificates.send_modify(|certificates| {
                certificates.retain(|name, _| names.contains(name));
                for name in names {
                    let certificate = |name: &String| Certificate::new(name.clone(), order(name));
                    certificates.entry(name).or_insert_with_key(certificate);
                }
            });
            if state.changed().await.is_err() {
                return;
            }
        }
    }

    /// Returns the answer to the challenge `http-01` with a token, for a certificate of this host.
    pub(crate) async fn proof(&self, token: &str) -> Option<Vec<u8>> {
        let proof = |it: &Certificate| it.order.get_http_01_key_auth(token);
        if let Some(proof) = self.certificates.borrow().values().find_map(proof) {
            return Some(proof.into());
        }
        fs::read(Path::new(WEBROOT).join(Path::new(token).file_name()?)).await.ok()
    }

    // r[proxy.tls]
    /// Serves a connection that begins with TLS, of a visitor or from another host. The name in its
    /// first message decides whether this host ends TLS, or passes every byte on to a service that
    /// has its own certificate. What another host passes on is for a service of this one.
    ///
    /// The service first receives a header of the PROXY protocol with the address of the visitor. The
    /// host that the visitor has reached writes it, and another one passes it on.
    pub(crate) async fn serve_tls(
        &self,
        stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
        visitor: Option<Visitor>,
    ) -> Result<(), Ended> {
        let end = Instant::now() + HEAD;
        let mut received = Vec::new();
        if let Some(Visitor { address, local, .. }) = visitor {
            let header = ProxyHeader::with_address(ProxiedAddress::stream(address, local));
            header.encode_v2(&mut received).expect("both addresses are of one connection");
        }
        let stream = InspectReader::new(stream, |bytes| received.extend_from_slice(bytes));
        let stream = if visitor.is_some() {
            ProxiedStream::unproxied(stream)
        } else {
            let header = ProxiedStream::create_from_tokio(stream, ParseConfig::default());
            timeout_at(end, header).await??
        };
        let start = timeout_at(end, LazyConfigAcceptor::new(Acceptor::default(), stream)).await??;
        let name = start.client_hello().server_name().unwrap_or_default().to_ascii_lowercase();
        let (hello, mut stream) = (start.accepted, start.io.into_inner().into_inner());
        let mut service = match (self.target(&name, "/"), visitor) {
            (Ok((Target::Tls(port), None)), _) => Either::Left(connect(port).await?),
            (Ok((Target::Tls(_), Some(host))), Some(_)) => {
                Either::Right(self.stream(host, Protocol::Tls).await?)
            }
            (_, Some(visitor)) => {
                let tls = self.certificates.borrow().get(&name).map(|it| it.tls.clone());
                let start = StartHandshake::from_parts(hello, stream);
                let handshake = start.into_stream(tls.ok_or("no address has this name")?);
                let stream = timeout_at(end, handshake).await??;
                return serve(stream, |request| self.answer(request, visitor)).await;
            }
            _ => return Err("no service of this host has this name".into()),
        };
        service.write_all(&received).await?;
        copy_bidirectional(&mut stream, &mut service).await?;
        Ok(())
    }
}
