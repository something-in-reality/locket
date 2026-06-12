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

/// The installer image a cloud machine becomes at first boot —
/// pinned like the toolchain; bumps are explicit diffs. The machine
/// reaches the installer alone, so the operator's first contact is the
/// finished installer: no ssh exists during the fragile window.
const INSTALLER_IMAGE: &str = "https://github.com/nix-community/nixos-images/releases/download/nixos-25.05/nixos-kexec-installer-noninteractive-x86_64-linux.tar.gz";

/// First-boot script: fetch the installer, become it. The image's run
/// script carries the host's network config and authorized keys across
/// the kexec, so the box answers afterwards exactly as before.
fn user_data() -> String {
    format!(
        "#!/bin/sh\nset -e\nmkdir -p /root/kexec\ncurl -fsSL {INSTALLER_IMAGE} | tar -xzf - -C /root/kexec\n/root/kexec/kexec/run\n"
    )
}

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
                "image": "ubuntu-24-04-x64",
                "size": cloud.size,
                "region": cloud.region,
                "ssh_keys": [format!("${{digitalocean_ssh_key.operator.fingerprint}}")],
                "user_data": user_data(),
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

    let mut resource = Map::new();
    resource.insert(
        "digitalocean_ssh_key".into(),
        json!({ "operator": { "name": "012-operator", "public_key": operator_pubkey.trim() } }),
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
            "user_data",
            "kexec",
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
