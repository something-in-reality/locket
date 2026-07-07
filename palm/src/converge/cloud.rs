//! Cloud resources: rendered to OpenTofu JSON (`clusters/<c>/cloud/main.tf.json`)
//! and applied. Existence only, and today that is exactly the relay: the
//! machine, its image, its DNS record. DigitalOcean is the one provider
//! rendered.

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

use crate::lock::manifest::{Manifest, Relay};
use crate::lock::resolve::Resolved;
use crate::proc;
use crate::seed::identity::{self, Seed};

/// Write `clusters/<c>/cloud/main.tf.json`. With an owned relay, the relay's
/// resources; with none but a cloud dir already present, the empty config so
/// converge prunes what a prior render created; otherwise nothing. Provider
/// tokens come from the environment, never the repo.
pub fn commit(seed: &Seed, resolved: &Resolved, root: &Path) -> Result<()> {
    let dir = root.join(format!("clusters/{}/cloud", resolved.lock.cluster));
    let Some(rendered) = config(
        seed,
        &resolved.manifest,
        &resolved.lock.cluster,
        dir.exists(),
    )?
    else {
        return Ok(());
    };
    let path = dir.join("main.tf.json");
    if fs::read_to_string(&path)
        .map(|old| old == rendered)
        .unwrap_or(false)
    {
        return Ok(());
    }
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    fs::write(&path, rendered).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// The config to commit: the rendered relay resources, the empty config to
/// decommission a prior render (`dir_exists`), or `None` when nothing is owned
/// and nothing was left behind.
fn config(
    seed: &Seed,
    manifest: &Manifest,
    cluster: &str,
    dir_exists: bool,
) -> Result<Option<String>> {
    match render(seed, manifest, cluster)? {
        Some(rendered) => Ok(Some(rendered)),
        None if dir_exists => Ok(Some(empty()?)),
        None => Ok(None),
    }
}

/// The providers-only tofu config: no resource, no data, no output. Applied
/// against existing state, `tofu apply` destroys everything — removing the
/// relay decommissions its cloud footprint.
fn empty() -> Result<String> {
    let mut root = Map::new();
    root.insert("terraform".into(), providers());
    Ok(serde_json::to_string_pretty(&Value::Object(root))? + "\n")
}

/// The `terraform.required_providers` block both renders share.
fn providers() -> Value {
    json!({
        "required_providers": {
            "digitalocean": { "source": "digitalocean/digitalocean" },
            "cloudflare": { "source": "cloudflare/cloudflare" },
        }
    })
}

/// Apply cloud resources; called before host convergence. Unset
/// `DIGITALOCEAN_TOKEN` is tolerated — hosts deploy fine without it.
pub fn converge(resolved: &Resolved, root: &Path) -> Result<()> {
    let base = format!("clusters/{}/cloud", resolved.lock.cluster);
    let dir = root.join(&base);
    if !dir.join("main.tf.json").is_file() {
        return Ok(());
    }
    if std::env::var_os("DIGITALOCEAN_TOKEN").is_none() {
        println!("cloud: resources declared but DIGITALOCEAN_TOKEN is unset — not converged");
        return Ok(());
    }
    // tofu's working files: the provider lock is part of the declaration
    // (committed); the plugin dir is machine-local.
    let gitignore = dir.join(".gitignore");
    if !gitignore.is_file() {
        fs::write(&gitignore, ".terraform/\n")
            .with_context(|| format!("writing {}", gitignore.display()))?;
    }
    proc::run_visible(
        Command::new("tofu")
            .current_dir(&dir)
            .args(["init", "-input=false"]),
        "tofu init",
    )?;
    proc::run_visible(
        Command::new("tofu")
            .current_dir(&dir)
            .args(["apply", "-input=false", "-auto-approve"]),
        "tofu apply",
    )?;
    println!("cloud: converged");
    Ok(())
}

/// Renders the cluster's cloud resources to OpenTofu JSON. Returns `None`
/// when the cluster owns no relay.
fn render(seed: &Seed, manifest: &Manifest, cluster: &str) -> Result<Option<String>> {
    let Some(Relay::Owned(relay)) = &manifest.cluster.relay else {
        return Ok(None);
    };
    // The provider refuses keyless machine creation; the registered key is a
    // derived fact whose private half never exists. It opens nothing.
    let operator_key = identity::operator_key(seed, cluster)?;

    let domain = relay.domain.as_str();
    let zone = domain.split('.').skip(1).collect::<Vec<_>>().join(".");
    // tofu identifiers must start with a letter or underscore; a zone like
    // 012.dev needs the prefix.
    let label = format!("zone_{}", zone.replace('.', "_"));

    let resource = json!({
        // The image carries the whole machine, so a new image replaces the
        // machine — the relay's entire converge story.
        "digitalocean_custom_image": { "relay": {
            "name": "012-relay",
            "url": relay.image,
            "regions": [relay.region],
        }},
        "digitalocean_ssh_key": { "operator": {
            "name": "012-operator",
            "public_key": operator_key,
        }},
        "digitalocean_droplet": { "relay": {
            "name": "relay",
            "image": "${digitalocean_custom_image.relay.id}",
            "size": relay.size,
            "region": relay.region,
            "ssh_keys": ["${digitalocean_ssh_key.operator.id}"],
        }},
        // The record follows the machine: the address is a reference, so a
        // replaced droplet re-points DNS by construction.
        "cloudflare_dns_record": { "relay": {
            "zone_id": format!("${{data.cloudflare_zone.{label}.zone_id}}"),
            "name": domain,
            "type": "A",
            "content": "${digitalocean_droplet.relay.ipv4_address}",
            "proxied": false,
            "ttl": 60,
        }},
    });

    let mut root = Map::new();
    root.insert("terraform".into(), providers());
    root.insert(
        "data".into(),
        json!({ "cloudflare_zone": { label: { "filter": { "name": zone } } } }),
    );
    root.insert("resource".into(), resource);
    root.insert(
        "output".into(),
        json!({ "relay": { "value": "${digitalocean_droplet.relay.ipv4_address}" } }),
    );

    Ok(Some(
        serde_json::to_string_pretty(&Value::Object(root))? + "\n",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed() -> Seed {
        Seed::test_only([7u8; 32])
    }

    #[test]
    fn renders_the_relay_existence() {
        let manifest = Manifest::parse(
            r#"
            [cluster.relay]
            domain = "relay.012.dev"
            size = "s-1vcpu-2gb"
            region = "syd1"
            image = "https://example.com/relay-v1.qcow2.gz"
            [hosts.host-a]
            system = "aarch64-linux"
            features = []
            "#,
        )
        .unwrap();
        let rendered = render(&seed(), &manifest, "dev").unwrap().unwrap();
        for needle in [
            "digitalocean_custom_image",
            "https://example.com/relay-v1.qcow2.gz",
            "012-relay",
            "digitalocean_ssh_key",
            "ssh-ed25519 ",
            "012-operator",
            "s-1vcpu-2gb",
            "cloudflare_dns_record",
            "relay.012.dev",
            "zone_012_dev",
            "ipv4_address",
            "\"output\"",
        ] {
            assert!(rendered.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn a_default_relay_renders_nothing() {
        let manifest = Manifest::parse(
            r#"
            [cluster]
            relay = "default"
            [hosts.host-a]
            system = "aarch64-linux"
            features = []
            "#,
        )
        .unwrap();
        assert!(render(&seed(), &manifest, "dev").unwrap().is_none());
    }

    #[test]
    fn no_relay_no_render() {
        let manifest = Manifest::parse(
            r#"
            [hosts.host-a]
            system = "x86_64-linux"
            features = []
            "#,
        )
        .unwrap();
        assert!(render(&seed(), &manifest, "dev").unwrap().is_none());
    }

    #[test]
    fn dropping_the_relay_writes_the_empty_config() {
        let manifest = Manifest::parse(
            r#"
            [hosts.host-a]
            system = "x86_64-linux"
            features = []
            "#,
        )
        .unwrap();
        // No cloud dir: nothing to decommission.
        assert!(config(&seed(), &manifest, "dev", false).unwrap().is_none());
        // A prior render left a cloud dir: write providers-only, which prunes
        // every resource on the next apply.
        let empty = config(&seed(), &manifest, "dev", true).unwrap().unwrap();
        assert!(empty.contains("required_providers"));
        assert!(!empty.contains("resource"));
        assert!(!empty.contains("digitalocean_droplet"));
    }
}
