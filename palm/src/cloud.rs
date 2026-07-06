//! Cloud resources rendered to OpenTofu JSON (`clusters/<c>/cloud/main.tf.json`);
//! generated, committed, never hand-edited. Existence only, and today that is
//! exactly the relay: the machine, its image, its DNS record. DigitalOcean is
//! the one provider rendered.

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

use crate::manifest::Manifest;

/// Renders the cluster's cloud resources to OpenTofu JSON. Returns `None`
/// when the cluster declares no relay.
pub fn render_tofu(manifest: &Manifest) -> Result<Option<String>> {
    let Some(relay) = &manifest.cluster.relay else {
        return Ok(None);
    };
    let Some(operator_key) = &manifest.cluster.operator_key else {
        bail!(
            "the cluster declares a relay but no `operator_key` — the provider \
             requires a registered ssh key to create a machine"
        );
    };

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
    root.insert(
        "terraform".into(),
        json!({
            "required_providers": {
                "digitalocean": { "source": "digitalocean/digitalocean" },
                "cloudflare": { "source": "cloudflare/cloudflare" },
            }
        }),
    );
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

    #[test]
    fn renders_the_relay_existence() {
        let manifest = Manifest::parse(
            r#"
            [cluster]
            operator_key = "ssh-ed25519 AAAAtest operator@test"
            [cluster.relay]
            domain = "relay.012.dev"
            contact = "ops@012.dev"
            size = "s-1vcpu-2gb"
            region = "syd1"
            image = "https://example.com/relay-v1.qcow2.gz"
            [hosts.dev-vm]
            system = "aarch64-linux"
            features = []
            "#,
        )
        .unwrap();
        let rendered = render_tofu(&manifest).unwrap().unwrap();
        for needle in [
            "digitalocean_custom_image",
            "https://example.com/relay-v1.qcow2.gz",
            "012-relay",
            "digitalocean_ssh_key",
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
    fn a_relay_without_an_operator_key_refuses() {
        let manifest = Manifest::parse(
            r#"
            [cluster.relay]
            domain = "relay.012.dev"
            contact = "ops@012.dev"
            size = "s-1vcpu-2gb"
            region = "syd1"
            image = "https://example.com/relay-v1.qcow2.gz"
            [hosts.dev-vm]
            system = "aarch64-linux"
            features = []
            "#,
        )
        .unwrap();
        assert!(render_tofu(&manifest).is_err());
    }

    #[test]
    fn no_relay_no_render() {
        let manifest = Manifest::parse(
            r#"
            [hosts.dev-vm]
            system = "x86_64-linux"
            features = []
            "#,
        )
        .unwrap();
        assert!(render_tofu(&manifest).unwrap().is_none());
    }
}
