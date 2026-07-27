//! Enrolment: the image this daemon boots was stamped with one host's medium,
//! so the first boot reads it, writes the identity it names, and switches into
//! the closure the medium names. The log is what every convergence from the
//! second onward folds off; the first needs none of it.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use iroh::protocol::Router;
use palm::converge::stamp;
use palm::mesh::enroll::{CMDLINE_KEY, Medium};
use tokio::net::TcpListener;
use tracing::{info, warn};

use crate::mesh::{self, SecretKey};
use crate::store;

/// The identity's home, as every composed member reads it back.
const KEY: &str = "/var/lib/012-member/iroh.key";

/// Where the machine mounts its ESP (`hardware/metal/pool.nix`). The UKI it
/// booted lies there, and the medium lies in the UKI.
const ESP: &str = "/boot";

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
    // The stamped cmdline: `enroll.medium=<base64>`, written into the image's
    // fixed cmdline region by the palm that built it.
    let cmdline = match carrier {
        Carrier::Cmdline => {
            Some(std::fs::read_to_string("/proc/cmdline").context("reading the kernel cmdline")?)
        }
        Carrier::Metadata => None,
    };
    let medium = match &cmdline {
        Some(cmdline) => medium_from_cmdline(cmdline)?,
        None => read_metadata().await?,
    };
    info!(cluster = %medium.cluster, host = %medium.host, "enrolling from the medium");
    write_key(&medium.key)?;
    // The identity is in /persist now, so the copy the disk carries has done
    // its one job — and it is a permanent identity in a place anyone who
    // reads the disk can find. Blanking it makes the exposure this one boot.
    if let Some(cmdline) = &cmdline {
        blank(cmdline)?;
    }
    converge(&medium).await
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
/// 0600, hex — a host enrols holding exactly the key the lock publishes for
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
        // Enrolment restarts until it converges, and one medium derives one key:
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

/// Blank the medium out of the UKI's cmdline region, leaving the words the
/// image booted with. The region is found the way palm found it to write it:
/// by the `init=` the running kernel was handed.
fn blank(cmdline: &str) -> Result<()> {
    let uki = uki(std::env::consts::ARCH)?;
    let region = stamp::region(&uki, booted(cmdline)?)?;
    let bytes = region.pad(region.head())?;
    region.patch(&uki, &bytes)?;
    info!(uki = %uki.display(), "the medium is off the disk");
    Ok(())
}

/// The system this kernel booted, from the `init=` it was handed — the string
/// palm found the cmdline region by, read back off the running machine.
fn booted(cmdline: &str) -> Result<&Path> {
    let init = cmdline
        .split_whitespace()
        .find_map(|word| word.strip_prefix("init="))
        .context("no init= on the kernel cmdline — this is not a 012 image")?;
    Path::new(init)
        .parent()
        .context("the cmdline's init= names no system")
}

/// The UKI the firmware ran, at the removable-media path the image writes it
/// to. Patching the file through the mount, rather than the partition under
/// it, is what keeps the write coherent with the filesystem holding it.
fn uki(arch: &str) -> Result<PathBuf> {
    let file = match arch {
        "aarch64" => "BOOTAA64.EFI",
        "x86_64" => "BOOTX64.EFI",
        other => bail!("`{other}` has no removable-media boot path"),
    };
    Ok(Path::new(ESP).join("EFI/BOOT").join(file))
}

/// Converge as the host the medium names: the identity is its own, and the
/// medium names the closure it starts on. `nix` realises that closure
/// from the local store when the bytes came aboard the image, and through
/// this member's own substituter face when they did not — one call either
/// way. The log is the second convergence's business, not this one's.
async fn converge(medium: &Medium) -> Result<()> {
    let relay = mesh::Relay::parse_opt(medium.relay.as_deref())?;
    let endpoint = mesh::endpoint(SecretKey::from_bytes(&medium.key), relay.as_ref()).await?;
    info!(id = %endpoint.id(), "joined the mesh");
    let blobs = store::Store::open(Path::new(store::STATE)).await?;
    let router = Router::builder(endpoint.clone())
        .accept(store::ALPN, blobs.protocol())
        .spawn();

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

    let closure = Path::new(medium.closure.as_str());
    info!(closure = %closure.display(), "switching into the first closure");
    let outcome = crate::converge::apply(closure);
    router.shutdown().await.ok();
    endpoint.close().await;
    outcome
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Carrier, booted, medium_from_cmdline, uki};
    use palm::lock::StorePath;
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
            closure: StorePath::try_from("/nix/store/aaaa-nixos-system-dev-3".to_string()).unwrap(),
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

    /// The blank has to find the same region palm stamped, and the only thing
    /// the running machine has to find it by is its own `init=`.
    #[test]
    fn the_cmdline_names_the_system_it_booted() {
        assert_eq!(
            booted("init=/nix/store/xxx-nixos-system/init console=tty0").unwrap(),
            Path::new("/nix/store/xxx-nixos-system")
        );
        assert!(booted("console=tty0 enroll.medium=AA==").is_err());
    }

    /// The removable-media path the image writes its UKI to
    /// (`substrate/image.nix`), which is the file the blank patches.
    #[test]
    fn the_uki_lies_where_the_image_wrote_it() {
        assert_eq!(
            uki("aarch64").unwrap(),
            Path::new("/boot/EFI/BOOT/BOOTAA64.EFI")
        );
        assert_eq!(
            uki("x86_64").unwrap(),
            Path::new("/boot/EFI/BOOT/BOOTX64.EFI")
        );
        assert!(uki("riscv64").is_err());
    }
}
