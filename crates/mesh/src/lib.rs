//! The 012 mesh: endpoint construction, the static roster, and the control
//! protocol. palm dials through this as the client; hostd accepts through it
//! as the server. Wide-area addressing comes entirely from the roster — no
//! lookup service exists; mDNS finds same-LAN peers opportunistically.
//!
//! Wire shape: one request per bidirectional stream, JSON-encoded, with the
//! stream's FIN as the frame boundary. `Request` is the protocol's single
//! type; every verb the mesh carries is a variant of it.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use iroh::endpoint::presets;
use iroh::{RelayMap, RelayMode};
use serde::{Deserialize, Serialize};

pub use iroh::endpoint::{RecvStream, SendStream};
pub use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, SecretKey};

/// ALPN of the control protocol. The trailing digit is the protocol version.
pub const ALPN: &[u8] = b"012/control/0";

/// ALPN of a named app component — every app answers its own protocol on
/// the shared router. The trailing digit is the protocol version.
pub fn app_alpn(name: &str) -> Vec<u8> {
    format!("012/app/{name}/0").into_bytes()
}

/// Dial budget; a peer that cannot complete a connection within it counts as
/// unreachable.
pub const DIAL_TIMEOUT: Duration = Duration::from_secs(5);

const REQUEST_LIMIT: usize = 64 * 1024;
const RESPONSE_LIMIT: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// Roster: the cluster as dialing material.

/// One peer as the roster declares it: a name and the key the name dials to.
#[derive(Debug, Clone)]
pub struct Peer {
    pub name: String,
    pub id: EndpointId,
}

/// Every peer a process may dial, plus the relay they all home to. The
/// roster is rendered from the world; holding one is the only addressing
/// knowledge any 012 process has.
#[derive(Debug, Clone)]
pub struct Roster {
    pub peers: Vec<Peer>,
    pub relay: Option<RelayUrl>,
}

impl Roster {
    /// Builds a roster from `(name, endpoint-id)` pairs as they appear in
    /// world.json and in hostd's config.
    pub fn parse<'a>(
        peers: impl IntoIterator<Item = (&'a str, &'a str)>,
        relay: Option<&str>,
    ) -> Result<Self> {
        let peers = peers
            .into_iter()
            .map(|(name, id)| {
                let id = id
                    .parse()
                    .with_context(|| format!("peer `{name}`: `{id}` is not an endpoint id"))?;
                Ok(Peer {
                    name: name.to_string(),
                    id,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let relay = relay
            .map(|url| {
                url.parse::<RelayUrl>()
                    .with_context(|| format!("`{url}` is not a relay url"))
            })
            .transpose()?;
        Ok(Roster { peers, relay })
    }

    /// The dialable address of a roster peer: its key plus the cluster relay.
    pub fn addr_for(&self, peer: &Peer) -> EndpointAddr {
        let mut addr = EndpointAddr::new(peer.id);
        if let Some(url) = &self.relay {
            addr = addr.with_relay_url(url.clone());
        }
        addr
    }

    /// The dialable address of a named peer, or `None` when the roster has no
    /// peer by that name.
    pub fn addr_of(&self, name: &str) -> Option<EndpointAddr> {
        self.peers
            .iter()
            .find(|p| p.name == name)
            .map(|p| self.addr_for(p))
    }
}

// ---------------------------------------------------------------------------
// Endpoint: the one shape every 012 process binds.

/// Binds an endpoint: identity from a derived protocol key, relay from the
/// roster, mDNS for same-LAN peers. No lookup service beyond the local
/// network — wide-area addressing comes entirely from the roster.
///
/// mDNS is opportunistic: networks without multicast (cloud datacenters,
/// build sandboxes) get an endpoint without it; the roster and relay carry
/// reachability either way.
pub async fn endpoint(secret: SecretKey, relay: Option<&RelayUrl>) -> Result<Endpoint> {
    let builder = || {
        let relay_mode = match relay {
            Some(url) => RelayMode::Custom(RelayMap::from(url.clone())),
            None => RelayMode::Disabled,
        };
        Endpoint::builder(presets::Minimal)
            .secret_key(secret.clone())
            .relay_mode(relay_mode)
            .alpns(vec![ALPN.to_vec()])
    };
    match builder()
        .address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder())
        .bind()
        .await
    {
        Ok(endpoint) => Ok(endpoint),
        Err(e) => {
            tracing::warn!("mdns unavailable, continuing without local discovery: {e}");
            builder().bind().await.context("binding iroh endpoint")
        }
    }
}

/// Loads a protocol key file: 64 hex characters, as palm delivers at
/// deploy.
pub fn load_secret_key(path: &Path) -> Result<SecretKey> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading key file {}", path.display()))?;
    let s = text.trim();
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("{} is not 64 hex characters", path.display());
    }
    let mut bytes = [0u8; 32];
    for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
        let pair = std::str::from_utf8(chunk).context("key file encoding")?;
        bytes[i] = u8::from_str_radix(pair, 16).context("key file encoding")?;
    }
    Ok(SecretKey::from_bytes(&bytes))
}

// ---------------------------------------------------------------------------
// The control protocol.

/// The control protocol's request type — the only thing the wire carries
/// toward a host. Every verb the mesh carries is a variant.
#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// This host's own report.
    Status,
    /// The whole fleet, folded by this host's component — its own report and
    /// every roster peer's.
    Fleet,
}

/// One row of a host's adjacency: a roster peer and whether a dial to it
/// completed.
#[derive(Debug, Serialize, Deserialize)]
pub struct PeerStatus {
    pub name: String,
    pub reachable: bool,
}

/// A host's self-report, produced by its control component.
#[derive(Debug, Serialize, Deserialize)]
pub struct StatusReport {
    pub host: String,
    pub generation: String,
    pub peers: Vec<PeerStatus>,
}

/// Client side: dials `addr`, sends one request, and decodes the response —
/// the response type is the request's.
async fn request<R: serde::de::DeserializeOwned>(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    req: &Request,
) -> Result<R> {
    let conn = tokio::time::timeout(DIAL_TIMEOUT, endpoint.connect(addr, ALPN))
        .await
        .context("dial timed out")?
        .context("dialing")?;
    let (mut send, mut recv) = conn.open_bi().await.context("opening control stream")?;
    send.write_all(&serde_json::to_vec(req).context("encoding request")?)
        .await
        .context("sending request")?;
    send.finish().context("finishing request stream")?;
    let body = recv
        .read_to_end(RESPONSE_LIMIT)
        .await
        .context("reading response")?;
    let response = serde_json::from_slice(&body).context("decoding response")?;
    conn.close(0u32.into(), b"done");
    Ok(response)
}

/// Asks a host for its own report.
pub async fn status(endpoint: &Endpoint, addr: EndpointAddr) -> Result<StatusReport> {
    request(endpoint, addr, &Request::Status).await
}

/// Asks one host to fold the whole fleet: it dials every roster peer's
/// control plane and returns the matrix.
pub async fn fleet(endpoint: &Endpoint, addr: EndpointAddr) -> Result<Vec<StatusReport>> {
    request(endpoint, addr, &Request::Fleet).await
}

/// Dials a named roster peer and reports only whether a connection forms.
pub async fn probe(endpoint: &Endpoint, roster: &Roster, name: &str) -> bool {
    let Some(addr) = roster.addr_of(name) else {
        return false;
    };
    match tokio::time::timeout(DIAL_TIMEOUT, endpoint.connect(addr, ALPN)).await {
        Ok(Ok(conn)) => {
            conn.close(0u32.into(), b"probe");
            true
        }
        _ => false,
    }
}

/// Server side: reads the one request framed on an accepted stream.
pub async fn read_request(recv: &mut RecvStream) -> Result<Request> {
    let body = recv
        .read_to_end(REQUEST_LIMIT)
        .await
        .context("reading request")?;
    serde_json::from_slice(&body).context("decoding request")
}

/// Server side: writes a response value and closes the frame. The value's
/// type is the request's — a `StatusReport` for `Status`, the reports for
/// `Fleet`.
pub async fn write_response<T: Serialize>(send: &mut SendStream, value: &T) -> Result<()> {
    send.write_all(&serde_json::to_vec(value).context("encoding response")?)
        .await
        .context("sending response")?;
    send.finish().context("finishing response stream")?;
    Ok(())
}
