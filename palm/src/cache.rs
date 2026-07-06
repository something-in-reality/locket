//! The cache's credentials, every one a leaf of the seed: the token secret
//! the cache validates against, the signing keypair its artifacts carry, and
//! the tokens palm mints. `ensure` pushes the derived keypair into the cache
//! so nothing the cache generates is ever trusted material.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::identity::{Seed, role_key};

/// The one cache a cluster runs; `ensure` creates it under this name and
/// every artifact signature carries it.
pub const NAME: &str = "012";

/// Where members reach the cache: the local carry on every host, the
/// service's own loopback socket on the cache host.
const ADDR: &str = "127.0.0.1:8090";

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
/// delivery — rotation is the next deploy.
pub fn push_token(seed: &Seed, cluster: &str) -> Result<Zeroizing<String>> {
    mint(
        seed,
        cluster,
        "builder",
        json!({ "r": true, "w": true }),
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
        json!({ "r": true, "w": true, "d": true, "cc": true,
                "cr": true, "cq": true, "cd": true }),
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
        Err(e) => return Err(anyhow!(e).context("reaching the cache — is its host converged?")),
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
        assert_eq!(claims["https://jwt.attic.rs/v1"]["caches"][NAME]["w"], true);

        let secret = role_key(&seed(), "dev", "cache/token").unwrap();
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_slice()).unwrap();
        mac.update(format!("{}.{}", parts[0], parts[1]).as_bytes());
        mac.verify_slice(&URL_SAFE_NO_PAD.decode(parts[2]).unwrap())
            .expect("signature verifies");
    }

    #[test]
    fn clusters_get_distinct_cache_keys() {
        assert_ne!(
            public_key(&seed(), "dev").unwrap(),
            public_key(&seed(), "prod").unwrap()
        );
    }
}
