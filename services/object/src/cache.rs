//! The binary cache: a loopback HTTP read surface rendered from the index and
//! streamed from the blob store. nix is a foreign consumer, adapted at its
//! home. A nar miss reads through the mesh from the first peer that serves it
//! and stays cached locally.

use std::convert::Infallible;
use std::io;
use std::sync::Arc;

use iroh_blobs::api::Error as BlobsError;

use crate::error::{Error, Result};
use futures_util::{StreamExt, TryStreamExt};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Bytes, Frame};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Response, StatusCode};
use hyper_util::rt::TokioIo;
use iroh_blobs::Hash;
use mesh::{Endpoint, EndpointAddr};
use tokio::net::TcpListener;
use tokio_util::io::ReaderStream;
use tracing::{debug, warn};

use protocol::{Digest, PathInfo};

use crate::{ALPN, Peers, Store};

/// Where the cache binds: every host's own substituter, from the one copy
/// the host's nix settings are rendered from (`protocol/machine.json`).
pub const ADDR: &str = protocol::Machine::declared().cache;

/// Nix asks substituters in ascending priority and cache.nixos.org is 40.
///
/// Either cache 404s on the other's paths, so the order decides only who pays
/// the miss: under 40 a public path costs a loopback 404, over it every cluster
/// path costs an internet round-trip.
const PRIORITY: u32 = 30;

type Body = UnsyncBoxBody<Bytes, io::Error>;

/// The binary cache over one host's store.
#[derive(Debug)]
pub struct Cache {
    store: Store,
    endpoint: Endpoint,
    /// Where a nar miss reads through to.
    ///
    /// The object hosts, tried in order, read at each miss from the watch the
    /// deploy fold writes, which is the newest Deploy's list and not the
    /// boot's.
    ///
    /// With none, a miss is a real miss.
    peers: tokio::sync::watch::Receiver<Peers>,
}

impl Cache {
    /// Returns the cache over `store`, reading misses through from `peers`.
    #[must_use]
    pub fn new(
        store: Store,
        endpoint: Endpoint,
        peers: tokio::sync::watch::Receiver<Peers>,
    ) -> Self {
        Self {
            store,
            endpoint,
            peers,
        }
    }
}

/// Serves the cache on `listener`, forever.
///
/// # Errors
///
/// [`Error::Io`] when the listener stops accepting.
pub async fn serve(listener: TcpListener, cache: Cache) -> Result<()> {
    let cache = Arc::new(cache);
    loop {
        let (stream, _) = listener.accept().await?;
        let cache = cache.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                let cache = cache.clone();
                async move { Ok::<_, Infallible>(respond(&cache, req.uri().path()).await) }
            });
            if let Err(e) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                debug!(error = &e as &dyn std::error::Error, "cache connection");
            }
        });
    }
}

/// Returns the answer to one request, by the route `path` names.
async fn respond(cache: &Cache, path: &str) -> Response<Body> {
    if path == "/nix-cache-info" {
        return text(format!(
            "StoreDir: {}\nPriority: {PRIORITY}\n",
            protocol::STORE_DIR
        ));
    }
    if let Some(hex) = path
        .strip_prefix("/nar/")
        .and_then(|p| p.strip_suffix(".nar"))
    {
        return match nar(cache, hex).await {
            Ok(response) => response,
            Err(e) => {
                // An unreachable peer or a failed fetch is a miss, not an
                // error: nix reports the path unsubstitutable and the next
                // attempt retries.
                warn!(nar = %hex, error = &e as &dyn std::error::Error, "nar unavailable");
                not_found()
            }
        };
    }
    if let Some(store_hash) = path
        .strip_prefix('/')
        .and_then(|p| p.strip_suffix(".narinfo"))
        .and_then(|hash| hash.parse::<Digest>().ok())
    {
        let held = cache
            .store
            .index
            .read()
            .expect("index lock")
            .path_info(&store_hash)
            .cloned();
        return match held {
            Some(held) => text(narinfo(&held)),
            None => not_found(),
        };
    }
    not_found()
}

/// Renders one path info as its narinfo: the exact text nix parses.
///
/// `NarHash` stays SRI as the log carries it; signatures verify against nix's
/// canonical fingerprint, not this rendering.
fn narinfo(info: &PathInfo) -> String {
    use std::fmt::Write as _;

    let mut out = format!(
        "StorePath: {}\nURL: nar/{}.nar\nCompression: none\nNarHash: {}\nNarSize: {}\nReferences: {}\n",
        info.store_path,
        Hash::from(*info.blob.as_bytes()).to_hex(),
        info.nar_hash,
        info.nar_size,
        info.references
            .iter()
            .map(protocol::StorePath::base_name)
            .collect::<Vec<_>>()
            .join(" "),
    );
    for sig in &info.signatures {
        writeln!(out, "Sig: {sig}").expect("a String never fails to grow");
    }
    if let Some(ca) = &info.ca {
        writeln!(out, "CA: {ca}").expect("a String never fails to grow");
    }
    out
}

/// Streams a nar from the local blob store, reading through the mesh first
/// when this host lacks it.
async fn nar(cache: &Cache, hex: &str) -> Result<Response<Body>> {
    // The path is whatever nix asked for: the hex `narinfo` rendered with
    // `Hash::to_hex`, read back as the 32 bytes it encodes.
    let Some(hash) = hex::decode(hex)
        .ok()
        .and_then(|address| <[u8; 32]>::try_from(address).ok())
        .map(Hash::from)
    else {
        return Ok(not_found());
    };
    // A sweep runs on its own schedule, and only what is tagged survives one.
    // The pin spans the read-through and the response after it, whose last
    // frame can be minutes behind its first. A stalled download writes
    // nothing, so nothing else shields its partial data.
    let pinned = cache
        .store
        .blobs
        .tags()
        .temp_tag(hash)
        .await
        .map_err(BlobsError::from)?;
    if !cache
        .store
        .blobs
        .blobs()
        .has(hash)
        .await
        .map_err(BlobsError::from)?
    {
        let peers = cache.peers.borrow().clone();
        let mut outcome = Err(Error::Peers);
        for peer in peers.others() {
            outcome = read_through(cache, peer, hash).await;
            if outcome.is_ok() {
                break;
            }
        }
        outcome?;
    }
    let stream = ReaderStream::new(cache.store.blobs.reader(hash))
        .map_ok(Frame::data)
        .scan(pinned, |_pinned, frame| std::future::ready(Some(frame)));
    Ok(Response::builder()
        .header("content-type", "application/x-nix-nar")
        .body(UnsyncBoxBody::new(StreamBody::new(stream)))
        .expect("static response"))
}

/// Reads one blob through from `peer`: the blob is the whole request, so a
/// peer that cannot serve it leaves the next one to try.
///
/// Bounded by [`crate::FETCH`] whole, so a stalled peer costs the deadline
/// and never hangs the request.
async fn read_through(cache: &Cache, peer: &EndpointAddr, hash: Hash) -> Result<()> {
    let attempt = async {
        let connection = cache
            .endpoint
            .connect(peer.clone(), ALPN)
            .await
            .map_err(Error::peer(peer.id))?;
        cache
            .store
            .blobs
            .remote()
            .fetch(connection, hash)
            .await
            .map_err(Error::peer(peer.id))?;
        Ok(())
    };
    tokio::time::timeout(crate::FETCH, attempt)
        .await
        .map_err(Error::peer(peer.id))?
}

/// Returns `body` as a plain-text response.
fn text(body: String) -> Response<Body> {
    Response::builder()
        .header("content-type", "text/plain")
        .body(UnsyncBoxBody::new(
            Full::new(Bytes::from(body)).map_err(|e| match e {}),
        ))
        .expect("static response")
}

/// Returns the empty 404 every miss answers with.
fn not_found() -> Response<Body> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(UnsyncBoxBody::new(
            Full::new(Bytes::new()).map_err(|e| match e {}),
        ))
        .expect("static response")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Returns the store path `text` names.
    fn path(text: &str) -> protocol::StorePath {
        text.parse().expect("a store path")
    }

    #[test]
    fn narinfo_renders_the_exact_text() {
        let info = PathInfo {
            store_path: path("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello-1.0"),
            nar_hash: "sha256-3HqjksZRNn6+KfY+8BAZXu3AmdR3Ndy+vlpYzw7wQi8=".into(),
            nar_size: 8848,
            references: vec![
                path("/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-glibc-2.39"),
                path("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello-1.0"),
            ],
            signatures: vec!["cluster:yAmLy1DqHoaHyx+cNR/7ak9szhj7zh7WL5A1maqH/9Q==".into()],
            ca: None,
            blob: protocol::Hash::from([0x0b; 32]),
        };
        assert_eq!(
            narinfo(&info),
            "StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello-1.0\n\
             URL: nar/0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b.nar\n\
             Compression: none\n\
             NarHash: sha256-3HqjksZRNn6+KfY+8BAZXu3AmdR3Ndy+vlpYzw7wQi8=\n\
             NarSize: 8848\n\
             References: bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-glibc-2.39 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello-1.0\n\
             Sig: cluster:yAmLy1DqHoaHyx+cNR/7ak9szhj7zh7WL5A1maqH/9Q==\n",
        );
    }

    #[test]
    fn narinfo_renders_empty_references_and_a_ca() {
        let info = PathInfo {
            store_path: path("/nix/store/cccccccccccccccccccccccccccccccc-src"),
            nar_hash: "sha256-AAAA".into(),
            nar_size: 1,
            references: vec![],
            signatures: vec![],
            ca: Some("fixed:r:sha256:BBBB".into()),
            blob: protocol::Hash::from([0x0c; 32]),
        };
        assert_eq!(
            narinfo(&info),
            "StorePath: /nix/store/cccccccccccccccccccccccccccccccc-src\n\
             URL: nar/0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c.nar\n\
             Compression: none\n\
             NarHash: sha256-AAAA\n\
             NarSize: 1\n\
             References: \n\
             CA: fixed:r:sha256:BBBB\n",
        );
    }
}
