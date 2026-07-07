//! The cluster cache: seed-derived credentials (the token secret it validates
//! against, its signing keypair, the tokens palm mints), `ensure` to converge
//! the cache to them, and `push` to upload a closure over attic's HTTP API.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::proc;
use crate::seed::identity::{Seed, role_key};

/// The one cache a cluster runs; `ensure` creates it under this name and
/// every artifact signature carries it.
pub const NAME: &str = "012";

/// Where members reach the cache: the local carry on every host, the
/// service's own loopback socket on the cache host. Enrollment recreates the
/// same address on the installer, so one URL means the cache everywhere.
pub(crate) const ADDR: &str = "127.0.0.1:8090";

/// The delivered environment file (`/var/lib/secrets/attic-env`): the HS256
/// secret the cache validates every token against.
pub fn env_file(seed: &Seed, cluster: &str) -> Result<Zeroizing<String>> {
    let secret = role_key(seed, cluster, "cache/token")?;
    Ok(Zeroizing::new(format!(
        "ATTIC_SERVER_TOKEN_HS256_SECRET_BASE64={}\n",
        STANDARD.encode(secret.as_slice())
    )))
}

/// The cache's nix signing public key (`012:…`) — a derived fact, written
/// into the lock so every host's nix trusts the cache's artifacts.
pub fn public_key(seed: &Seed, cluster: &str) -> Result<String> {
    let key = signing_key(seed, cluster)?;
    Ok(format!(
        "{NAME}:{}",
        STANDARD.encode(key.verifying_key().to_bytes())
    ))
}

/// The builder's push credential (`/var/lib/secrets/attic-push.token`):
/// pull and push on the cluster cache, nothing else. Minted fresh every
/// delivery, but attic has no revocation — a leaked token stays valid until
/// its `exp`, so the 90-day validity is the whole exposure bound.
pub fn push_token(seed: &Seed, cluster: &str) -> Result<Zeroizing<String>> {
    mint(
        seed,
        cluster,
        "builder",
        json!({ "r": 1, "w": 1 }),
        Duration::from_secs(90 * 24 * 3600),
    )
}

/// Converge the cache service to the derived facts: the cache exists, is
/// public to the mesh, and signs with the seed-derived keypair. Idempotent;
/// call whenever the cache host may be listening.
pub fn ensure(seed: &Seed, cluster: &str) -> Result<()> {
    let admin = mint(
        seed,
        cluster,
        "palm",
        json!({ "r": 1, "w": 1, "d": 1, "cc": 1, "cr": 1, "cq": 1, "cd": 1 }),
        Duration::from_secs(300),
    )?;
    let key = signing_key(seed, cluster)?;
    let keypair = json!({
        "Keypair": format!("{NAME}:{}", STANDARD.encode(key.to_keypair_bytes()))
    });
    let url = format!("http://{ADDR}/_api/v1/cache-config/{NAME}");
    let auth = format!("Bearer {}", admin.as_str());

    let exists = match ureq::get(&url).set("Authorization", &auth).call() {
        Ok(_) => true,
        Err(ureq::Error::Status(404, _)) => false,
        Err(e) => return Err(anyhow!(e).context("reaching the cache")),
    };
    let (req, body) = if exists {
        // PATCH converges keypair and visibility; the rest keeps its value.
        (
            ureq::request("PATCH", &url),
            json!({ "keypair": keypair, "is_public": true }),
        )
    } else {
        (
            ureq::post(&url),
            json!({
                "keypair": keypair,
                "is_public": true,
                "store_dir": "/nix/store",
                "priority": 41,
                "upstream_cache_key_names": ["cache.nixos.org-1"],
            }),
        )
    };
    req.set("Authorization", &auth)
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
        .map_err(|e| anyhow!("configuring the cache: {e}"))?;
    println!("cache: ensured — public, signing as `{NAME}`");
    Ok(())
}

fn signing_key(seed: &Seed, cluster: &str) -> Result<ed25519_dalek::SigningKey> {
    let scalar = role_key(seed, cluster, "cache/signing")?;
    Ok(ed25519_dalek::SigningKey::from_bytes(&scalar))
}

/// An HS256 JWT under the cache's claim namespace — the shape the cache
/// (attic) validates. 15 lines beat a jwt crate's dependency tree.
///
/// `perms` are integers, not booleans: attic decodes each permission with
/// `serde_with::BoolFromInt`, which accepts `1`/`0` and rejects a JSON bool.
fn mint(
    seed: &Seed,
    cluster: &str,
    sub: &str,
    perms: serde_json::Value,
    validity: Duration,
) -> Result<Zeroizing<String>> {
    let secret = role_key(seed, cluster, "cache/token")?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the clock predates 1970")?
        .as_secs();
    let claims = json!({
        "sub": sub,
        "iat": now,
        "nbf": now,
        "exp": now + validity.as_secs(),
        "https://jwt.attic.rs/v1": { "caches": { NAME: perms } },
    });
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    let signing_input = format!("{header}.{payload}");
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_slice()).map_err(|e| anyhow!("hmac key: {e}"))?;
    mac.update(signing_input.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(Zeroizing::new(format!("{signing_input}.{sig}")))
}

// ---------------------------------------------------------------------------
// Push: the builder uploads a closure over attic's HTTP API. The bytes ride
// the mesh through the local carry like every other cache request.

/// Header naming the byte length of the narinfo at the head of an upload body.
const NAR_INFO_PREAMBLE_SIZE: &str = "X-Attic-Nar-Info-Preamble-Size";

/// Push `toplevel` and its whole closure to the cluster cache, returning the
/// number of paths uploaded. `token` is the builder's push credential. Paths
/// already present are skipped; each missing path's NAR streams straight from
/// `nix-store --dump` into the PUT body.
pub fn push(token: &str, toplevel: &Path) -> Result<usize> {
    let infos = path_infos(toplevel)?;
    let missing = missing_paths(token, &infos)?;
    let mut pushed = 0;
    for info in &infos {
        if missing.contains(&info.store_hash) {
            upload(token, info)?;
            pushed += 1;
        }
    }
    Ok(pushed)
}

/// One store path's upload metadata, in attic's shape: the server validates
/// the streamed NAR against `nar_hash` and `nar_size`.
struct Info {
    path: String,
    store_hash: String,
    nar_hash: String,
    nar_size: u64,
    references: Vec<String>,
    sigs: Vec<String>,
    ca: Option<String>,
}

/// `nix path-info` over the closure, projected into attic's shape: the NAR
/// hash retyped `sha256:<hex>`, references reduced to base names.
fn path_infos(toplevel: &Path) -> Result<Vec<Info>> {
    #[derive(Deserialize)]
    struct Raw {
        #[serde(rename = "narHash")]
        nar_hash: String,
        #[serde(rename = "narSize")]
        nar_size: u64,
        #[serde(default)]
        references: Vec<String>,
        #[serde(default)]
        signatures: Vec<String>,
        #[serde(default)]
        ca: Option<String>,
    }
    let out = proc::output(
        Command::new("nix")
            .args(["path-info", "--recursive", "--json"])
            .arg(toplevel),
        "nix path-info",
    )?;
    let raw: BTreeMap<String, Raw> = serde_json::from_str(&out).context("parsing nix path-info")?;
    raw.into_iter()
        .map(|(path, r)| {
            Ok(Info {
                store_hash: store_hash(&path)?,
                nar_hash: nar_hash_typed(&r.nar_hash)?,
                nar_size: r.nar_size,
                references: r
                    .references
                    .iter()
                    .map(|p| base_name(p).to_string())
                    .collect(),
                sigs: r.signatures,
                ca: r.ca,
                path,
            })
        })
        .collect()
}

/// The subset of the closure the cache does not already hold.
fn missing_paths(token: &str, infos: &[Info]) -> Result<HashSet<String>> {
    let hashes: Vec<&str> = infos.iter().map(|i| i.store_hash.as_str()).collect();
    let url = format!("http://{ADDR}/_api/v1/get-missing-paths");
    let body = json!({ "cache": NAME, "store_path_hashes": hashes });
    #[derive(Deserialize)]
    struct Resp {
        missing_paths: Vec<String>,
    }
    let body = ureq::post(&url)
        .set("Authorization", &format!("Bearer {token}"))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
        .map_err(|e| anyhow!("querying missing paths: {e}"))?
        .into_string()
        .context("reading missing paths")?;
    let resp: Resp = serde_json::from_str(&body).context("parsing missing paths")?;
    Ok(resp.missing_paths.into_iter().collect())
}

/// Upload one path: the narinfo leads the body, its length in the preamble
/// header, and the NAR export streams behind it.
fn upload(token: &str, info: &Info) -> Result<()> {
    let narinfo = json!({
        "cache": NAME,
        "store_path_hash": info.store_hash,
        "store_path": info.path,
        "references": info.references,
        "system": null,
        "deriver": null,
        "sigs": info.sigs,
        "ca": info.ca,
        "nar_hash": info.nar_hash,
        "nar_size": info.nar_size,
    });
    let preamble = narinfo.to_string().into_bytes();
    let preamble_len = preamble.len();

    let mut dump = Command::new("nix-store")
        .arg("--dump")
        .arg(&info.path)
        .stdout(Stdio::piped())
        .spawn()
        .context("running nix-store --dump")?;
    let nar = dump.stdout.take().context("dump stdout")?;
    let body = std::io::Cursor::new(preamble).chain(nar);

    let url = format!("http://{ADDR}/_api/v1/upload-path");
    let sent = ureq::put(&url)
        .set("Authorization", &format!("Bearer {token}"))
        .set(NAR_INFO_PREAMBLE_SIZE, &preamble_len.to_string())
        .send(body);
    let status = dump.wait().context("waiting for nix-store --dump")?;
    match sent {
        Ok(_) => {
            if !status.success() {
                bail!("nix-store --dump exited with {status}");
            }
            Ok(())
        }
        Err(e) => Err(anyhow!("uploading {}: {e}", info.path)),
    }
}

/// The 32-character hash portion of a store path's base name.
fn store_hash(path: &str) -> Result<String> {
    base_name(path)
        .get(..32)
        .map(str::to_string)
        .with_context(|| format!("`{path}` has no store-path hash"))
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `sha256-<base64>` (nix's SRI form) → `sha256:<hex>` (attic's typed form).
fn nar_hash_typed(sri: &str) -> Result<String> {
    let b64 = sri
        .strip_prefix("sha256-")
        .with_context(|| format!("`{sri}` is not an sha256 SRI hash"))?;
    let bytes = STANDARD.decode(b64).context("decoding the nar hash")?;
    Ok(format!("sha256:{}", hex::encode(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed() -> Seed {
        Seed::test_only([7u8; 32])
    }

    #[test]
    fn the_public_key_matches_the_keypair() {
        let key = signing_key(&seed(), "dev").unwrap();
        let public = public_key(&seed(), "dev").unwrap();
        let (name, b64) = public.split_once(':').unwrap();
        assert_eq!(name, NAME);
        assert_eq!(
            STANDARD.decode(b64).unwrap(),
            key.verifying_key().to_bytes()
        );
        // attic's canonical keypair is seed ‖ pk; the public half must be
        // its tail, or the cache would sign with a key nobody trusts.
        assert_eq!(key.to_keypair_bytes()[32..], key.verifying_key().to_bytes());
    }

    #[test]
    fn tokens_verify_under_the_derived_secret() {
        let token = push_token(&seed(), "dev").unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        // Integer, not boolean: attic reads perms with serde_with::BoolFromInt,
        // which rejects a JSON bool.
        assert_eq!(claims["https://jwt.attic.rs/v1"]["caches"][NAME]["w"], 1);

        let secret = role_key(&seed(), "dev", "cache/token").unwrap();
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_slice()).unwrap();
        mac.update(format!("{}.{}", parts[0], parts[1]).as_bytes());
        mac.verify_slice(&URL_SAFE_NO_PAD.decode(parts[2]).unwrap())
            .expect("signature verifies");
    }

    #[test]
    fn nar_hash_retypes_sri_to_attic() {
        // A known 32-byte digest: 0x00..0x1f, its SRI and typed forms.
        let bytes: [u8; 32] = std::array::from_fn(|i| i as u8);
        let sri = format!("sha256-{}", STANDARD.encode(bytes));
        assert_eq!(
            nar_hash_typed(&sri).unwrap(),
            format!("sha256:{}", hex::encode(bytes))
        );
        assert!(nar_hash_typed("md5-whatever").is_err());
    }

    #[test]
    fn store_hash_is_the_leading_name_hash() {
        let path = "/nix/store/q1nq6fylbczrsj7k9bqc9dzf660q63v3-bash-5.3";
        assert_eq!(
            store_hash(path).unwrap(),
            "q1nq6fylbczrsj7k9bqc9dzf660q63v3"
        );
        assert_eq!(base_name(path), "q1nq6fylbczrsj7k9bqc9dzf660q63v3-bash-5.3");
    }

    #[test]
    fn clusters_get_distinct_cache_keys() {
        assert_ne!(
            public_key(&seed(), "dev").unwrap(),
            public_key(&seed(), "prod").unwrap()
        );
    }
}
