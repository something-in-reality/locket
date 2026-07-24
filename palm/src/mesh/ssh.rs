//! `palm ssh <cluster-dir>/<host>`: a seedless stdio bridge for ssh's
//! ProxyCommand. Reads the committed lock for the host's endpoint and the
//! cluster relay, dials `012/ssh/0`, and copies stdin⇄stream until EOF.

use std::path::Path;

use anyhow::{Context, Result};

use crate::lock::Lock;
use crate::mesh::{Relay, dial, endpoint};

/// The ssh forwarding ALPN the member daemon serves on every host. A wire
/// constant, not shared code — palm and the member daemon meet only at the
/// lock and the key.
const ALPN: &[u8] = b"012/ssh/0";

/// Bridge stdin/stdout to `host`'s sshd over the mesh, reading
/// `<cluster>/cluster.lock` for the host's endpoint id and the cluster relay.
pub fn run(cluster: &Path, host: &str) -> Result<()> {
    let lock_path = cluster.join("cluster.lock");
    let text = std::fs::read_to_string(&lock_path)
        .with_context(|| format!("reading {}", lock_path.display()))?;
    let lock: Lock =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", lock_path.display()))?;
    let id = lock
        .hosts
        .get(host)
        .with_context(|| format!("lock names no host `{host}`"))?
        .endpoint
        .to_string();
    let relay = Relay::parse_opt(lock.relay.as_deref())?;

    tokio::runtime::Runtime::new()?.block_on(async {
        let ep = endpoint(relay.as_ref(), Vec::new(), None).await?;
        let conn = dial(&ep, &id, &[], relay.as_ref(), ALPN).await?;
        let (send, recv) = conn.open_bi().await.context("opening the ssh stream")?;
        tracing::info!(%host, "dialed sshd over the mesh");

        // stdin/stdout is one duplex, the mesh stream the other; copy both ways
        // until EOF — the same pipe the member daemon runs against sshd at the far
        // end. The
        // ssh client speaks its ident string first, so the far side's stream
        // opens without waiting on the server.
        let mut local = tokio::io::join(tokio::io::stdin(), tokio::io::stdout());
        let mut stream = tokio::io::join(recv, send);
        tokio::io::copy_bidirectional(&mut local, &mut stream)
            .await
            .context("bridging ssh over the mesh")?;
        ep.close().await;
        Ok(())
    })
}
