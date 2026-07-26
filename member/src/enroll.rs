//! Birth: the image this daemon boots was stamped with one host's medium, so
//! the first boot reads it, writes the identity it names, and converges.
//! Birth is the first convergence — the fold that follows is the one every
//! member runs forever after.

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use event_log::Log;
use iroh::protocol::Router;
use palm::mesh::enroll::{CMDLINE_KEY, Medium};
use tokio::net::TcpListener;
use tracing::{info, warn};

use crate::mesh::{self, SecretKey};
use crate::store;

/// The identity's home, as every composed member reads it back.
const KEY: &str = "/var/lib/012-member/iroh.key";

/// The provider's metadata blob, fetched from 169.254.169.254 and cached by
/// the unit the provider's own NixOS module brings; `user_data` carries the
/// medium.
const METADATA: &str = "/run/do-metadata/v1.json";

/// How the medium arrives — fixed by the image the daemon runs in. The
/// cmdline is the medium's home; a provider that will not let us stamp one
/// hands the same blob to its machine as user_data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carrier {
    Cmdline,
    Metadata,
}

impl FromStr for Carrier {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "cmdline" => Ok(Carrier::Cmdline),
            "metadata" => Ok(Carrier::Metadata),
            other => bail!("`{other}` is not an enroll carrier (cmdline|metadata)"),
        }
    }
}

pub async fn run(carrier: Carrier) -> Result<()> {
    let medium = match carrier {
        Carrier::Cmdline => read_cmdline()?,
        Carrier::Metadata => read_metadata().await?,
    };
    info!(cluster = %medium.cluster, host = %medium.host, "born of the medium");
    write_key(&medium.key)?;
    converge(&medium).await
}

/// The stamped cmdline: `enroll.medium=<base64>`, written into the image's
/// fixed cmdline region by the palm that built it.
fn read_cmdline() -> Result<Medium> {
    let cmdline = std::fs::read_to_string("/proc/cmdline").context("reading the kernel cmdline")?;
    medium_from_cmdline(&cmdline)
}

fn medium_from_cmdline(cmdline: &str) -> Result<Medium> {
    let word = cmdline
        .split_whitespace()
        .find_map(|word| word.strip_prefix(CMDLINE_KEY))
        .with_context(|| format!("no {CMDLINE_KEY} on the kernel cmdline — an unstamped image?"))?;
    decode(word)
}

/// Wait for the cached metadata blob, then read the medium from its
/// `user_data`. A machine created before its medium carries none — keep
/// failing until one arrives aboard.
async fn read_metadata() -> Result<Medium> {
    let mut waited = 0u64;
    while !Path::new(METADATA).exists() {
        if waited.is_multiple_of(30) {
            info!(path = METADATA, "waiting for the medium");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        waited += 2;
    }
    let blob: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(METADATA).with_context(|| format!("reading {METADATA}"))?,
    )
    .context("parsing the metadata blob")?;
    let word = blob["user_data"]
        .as_str()
        .context("the metadata carries no user_data — no medium aboard")?;
    decode(word.trim())
}

fn decode(word: &str) -> Result<Medium> {
    use base64::Engine;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(word)
        .context("decoding the medium")?;
    Medium::decode(&blob)
}

/// The identity, at the path the composed system loads it from: root-owned,
/// 0600, hex — a host is born holding exactly the key the lock publishes for
/// its name.
fn write_key(key: &[u8; 32]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = Path::new(KEY).parent().expect("the key path has a parent");
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let hex = zeroize::Zeroizing::new(format!("{}\n", hex::encode(key)));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(KEY)
    {
        Ok(mut file) => file
            .write_all(hex.as_bytes())
            .with_context(|| format!("writing {KEY}")),
        // Birth restarts until it converges, and one medium derives one key:
        // a key already here is this key, or this host is already someone.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let held = zeroize::Zeroizing::new(
                std::fs::read_to_string(KEY).with_context(|| format!("reading {KEY}"))?,
            );
            if *held != *hex {
                bail!("{KEY} holds an identity that is not the medium's");
            }
            Ok(())
        }
        Err(e) => Err(e).with_context(|| format!("creating {KEY}")),
    }
}

/// Converge as the host the medium names: the identity is its own, and the
/// medium says where the cluster is — the log its first deploy folds off, and
/// the holders its first closure's bytes come from.
async fn converge(medium: &Medium) -> Result<()> {
    let relay = mesh::Relay::parse_opt(medium.relay.as_deref())?;
    let endpoint = mesh::endpoint(SecretKey::from_bytes(&medium.key), relay.as_ref()).await?;
    info!(id = %endpoint.id(), "joined the mesh");
    let blobs = store::Store::open(Path::new(store::STATE)).await?;
    let router = Router::builder(endpoint.clone())
        .accept(store::ALPN, blobs.protocol())
        .spawn();

    // A newborn folds off a log that is already running, so the one host it
    // cannot be is that log — say so rather than dial ourselves forever.
    if medium.log == endpoint.id() {
        bail!(
            "the medium names this host as the cluster's log — nothing to fold a first deploy off"
        );
    }

    // The closure's facts come off the log, its bytes through this member's
    // own face — read through to a holder, exactly as a grown member reads
    // through to the builder.
    let broker = mesh::addr(relay.as_ref(), medium.log);
    let index = blobs.index.clone();
    let fold = Log::open_mesh(endpoint.clone(), broker.clone()).await?;
    tokio::spawn(async move {
        if let Err(e) = store::fold::run(fold, index).await {
            warn!(error = format!("{e:#}"), "the store fold died");
        }
    });
    let listener = TcpListener::bind(store::face::ADDR)
        .await
        .with_context(|| format!("binding the substituter face at {}", store::face::ADDR))?;
    let holder = medium
        .holders
        .first()
        .map(|id| mesh::addr(relay.as_ref(), *id));
    let face = store::face::Face::new(blobs, endpoint.clone(), holder);
    tokio::spawn(async move {
        if let Err(e) = store::face::serve(listener, face).await {
            warn!(error = format!("{e:#}"), "the substituter face died");
        }
    });

    let log = Log::open_mesh(endpoint.clone(), broker).await?;
    let outcome = crate::converge::run(&log, &medium.host).await;
    router.shutdown().await.ok();
    endpoint.close().await;
    outcome
}

#[cfg(test)]
mod tests {
    use super::{Carrier, medium_from_cmdline};
    use palm::mesh::enroll::Medium;

    fn stamped(medium: &Medium) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(medium.encode().unwrap())
    }

    fn medium() -> Medium {
        Medium {
            cluster: "dev".into(),
            host: "dev-3".into(),
            key: zeroize::Zeroizing::new([9u8; 32]),
            relay: None,
            log: iroh::SecretKey::from_bytes(&[3u8; 32]).public(),
            holders: Vec::new(),
        }
    }

    #[test]
    fn carrier_is_one_of_two_words() {
        assert_eq!("cmdline".parse::<Carrier>().unwrap(), Carrier::Cmdline);
        assert_eq!("metadata".parse::<Carrier>().unwrap(), Carrier::Metadata);
        assert!("disk".parse::<Carrier>().is_err());
        assert!("".parse::<Carrier>().is_err());
    }

    /// The stamp lands between the image's own words and the region's
    /// padding; the medium is read out of exactly that.
    #[test]
    fn the_cmdline_carries_the_medium() {
        let cmdline = format!(
            "init=/nix/store/xxx/init loglevel=4 enroll.medium={}      \n",
            stamped(&medium())
        );
        assert_eq!(medium_from_cmdline(&cmdline).unwrap(), medium());
    }

    #[test]
    fn an_unstamped_cmdline_refuses() {
        let err = medium_from_cmdline("init=/nix/store/xxx/init loglevel=4")
            .unwrap_err()
            .to_string();
        assert!(err.contains("enroll.medium"), "{err}");
    }

    #[test]
    fn a_malformed_stamp_refuses() {
        let err = medium_from_cmdline("enroll.medium=not!!!base64")
            .unwrap_err()
            .to_string();
        assert!(err.contains("decoding"), "{err}");
    }
}
