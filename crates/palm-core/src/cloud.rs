//! Cloud resources, rendered: `[hosts.<h>.cloud]` declarations become
//! OpenTofu JSON (`cloud/main.tf.json` in the data repo — generated,
//! committed, never hand-edited; tofu's native JSON syntax, no HCL).
//!
//! The render covers existence only: the machine, its size and region,
//! the operator's key on it, and the relay's DNS record following the
//! machine's address. OS identity stays with bootstrap.

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

use crate::model::Manifest;

/// The seed image cloud machines are born from: NixOS carrying the
/// platform's own integration, so the fabric never meets a guest it
/// doesn't recognize (kexec'd installers fell off DO's network — the
/// ledger holds the autopsy). palm's artifact (`packages.
/// digitalocean-image`), published by the operator; pinned like the
/// toolchain, bumps are explicit diffs.
const SEED_IMAGE: &str = "https://github.com/something-in-reality/012-images/releases/download/do-seed-v1/nixos-do-seed.qcow2.gz";

/// Renders the cluster's cloud resources. `operator_pubkey` is the
/// operator's SSH public key, installed on every created machine so first
/// contact is keyed by construction. Returns `None` when no host declares
/// a cloud existence.
pub fn render_tofu(manifest: &Manifest, operator_pubkey: &str) -> Result<Option<String>> {
    let mut droplets = Map::new();
    let mut records = Map::new();
    let mut zones = Map::new();

    for (host, decl) in &manifest.hosts {
        let Some(cloud) = &decl.cloud else {
            continue;
        };
        if cloud.provider != "digitalocean" {
            bail!(
                "host `{host}`: cloud provider `{}` has no renderer yet",
                cloud.provider
            );
        }
        droplets.insert(
            host.to_string(),
            json!({
                "name": host.to_string(),
                "image": format!("${{digitalocean_custom_image.seed.id}}"),
                "size": cloud.size,
                "region": cloud.region,
                "ssh_keys": [format!("${{digitalocean_ssh_key.operator.fingerprint}}")],
            }),
        );

        // A relay host's record follows the machine: the address is a
        // reference, so a recreated droplet re-points DNS by construction.
        if let Some(domain) = decl
            .settings
            .get("relay")
            .and_then(|r| r.get("domain"))
            .and_then(|d| d.as_str())
        {
            let zone = domain.split('.').skip(1).collect::<Vec<_>>().join(".");
            // tofu identifiers must start with a letter or underscore; a
            // zone like 012.dev needs the prefix.
            let label = format!("zone_{}", zone.replace('.', "_"));
            zones.insert(label.clone(), json!({ "filter": { "name": zone } }));
            records.insert(
                host.to_string(),
                json!({
                    "zone_id": format!("${{data.cloudflare_zone.{label}.zone_id}}"),
                    "name": domain,
                    "type": "A",
                    "content": format!("${{digitalocean_droplet.{host}.ipv4_address}}"),
                    "proxied": false,
                    "ttl": 60,
                }),
            );
        }
    }

    if droplets.is_empty() {
        return Ok(None);
    }

    // Every machine's address is exported; deploy reads it back as the
    // host's transport target — the address follows the machine.
    let outputs: Map<String, Value> = droplets
        .keys()
        .map(|host| {
            let value =
                json!({ "value": format!("${{digitalocean_droplet.{host}.ipv4_address}}") });
            (host.clone(), value)
        })
        .collect();

    let regions: std::collections::BTreeSet<&str> = manifest
        .hosts
        .values()
        .filter_map(|d| d.cloud.as_ref())
        .map(|c| c.region.as_str())
        .collect();

    let mut resource = Map::new();
    resource.insert(
        "digitalocean_ssh_key".into(),
        json!({ "operator": { "name": "012-operator", "public_key": operator_pubkey.trim() } }),
    );
    resource.insert(
        "digitalocean_custom_image".into(),
        json!({ "seed": {
            "name": "012-nixos-seed",
            "url": SEED_IMAGE,
            "regions": regions,
        }}),
    );
    resource.insert("digitalocean_droplet".into(), Value::Object(droplets));
    if !records.is_empty() {
        resource.insert("cloudflare_dns_record".into(), Value::Object(records));
    }

    let mut root = Map::new();
    root.insert(
        "terraform".into(),
        json!({
            "required_providers": {
                "digitalocean": { "source": "digitalocean/digitalocean" },
                "cloudflare": { "source": "cloudflare/cloudflare" },
            }
        }),
    );
    root.insert("resource".into(), Value::Object(resource));
    root.insert("output".into(), Value::Object(outputs));
    if !zones.is_empty() {
        root.insert(
            "data".into(),
            json!({ "cloudflare_zone": Value::Object(zones) }),
        );
    }

    Ok(Some(
        serde_json::to_string_pretty(&Value::Object(root))? + "\n",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_droplet_key_and_record() {
        let manifest = Manifest::parse(
            r#"
            [hosts.digital-ocean-1]
            hardware = "cloud"
            features = ["relay"]
            [hosts.digital-ocean-1.cloud]
            provider = "digitalocean"
            size = "s-1vcpu-2gb"
            region = "syd1"
            [hosts.digital-ocean-1.relay]
            domain = "relay.012.dev"
            contact = "ops@012.dev"
            "#,
        )
        .unwrap();
        let rendered = render_tofu(&manifest, "ssh-ed25519 AAAA test")
            .unwrap()
            .unwrap();
        for needle in [
            "digitalocean_droplet",
            "s-1vcpu-2gb",
            "ipv4_address",
            "relay.012.dev",
            "cloudflare_dns_record",
            "012-operator",
            "\"output\"",
            "zone_012_dev",
            "custom_image",
            "012-nixos-seed",
        ] {
            assert!(rendered.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn no_cloud_no_render() {
        let manifest = Manifest::parse(
            r#"
            [hosts.dev-vm]
            hardware = "vm"
            features = []
            "#,
        )
        .unwrap();
        assert!(render_tofu(&manifest, "key").unwrap().is_none());
    }
}
