//! `cluster.tf.json`, rendered from the lock. Tofu holds the network plane
//! and the instances — the relational half — and holds no state between
//! ceremonies: every resource that already exists is imported into a fresh
//! state, so one apply reconciles what is there with what the lock says.
//!
//! Two rules make that round trip lossless, and both are load-bearing rather
//! than stylistic: identity-free `metadata` (never `metadata_startup_script`,
//! which imports unset and reads as a rebuild), and `ignore_changes` naming
//! exactly `labels`.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::cloud::gcp::policy;
use crate::cloud::{Actual, BELMONT, CLUSTER, HOST, MANAGED_BY};

/// The prefix every name palm gives a resource carries, so a listing reads at
/// a glance and a name says whose it is. Discovery matches the whole name
/// this module composes rather than the prefix: cluster names nest, so a
/// prefix is a narrowing and never a scoping.
pub const PREFIX: &str = "belmont";

/// What the lock asks the provider for.
pub struct Plan<'a> {
    pub project: &'a str,
    pub cluster: &'a str,
    pub region: &'a str,
    pub instances: Vec<Instance>,
    /// What the provider already holds. Each match becomes an `import`
    /// block: with no state to remember them, an existing resource that is
    /// not imported is one an apply tries to create a second time. An
    /// instance is imported at the zone it is actually in, so a host that
    /// moved zones is one tofu replaces rather than duplicates.
    pub actual: &'a Actual,
}

/// One instance, entirely as the lock decides it. Both the image and the
/// disk size are ForceNew fields, so every value here is a committed one:
/// a machine is replaced when the lock changes, and at no other moment.
pub struct Instance {
    pub host: String,
    pub zone: String,
    pub machine_type: String,
    /// The image's content-addressed name, as the lock records it.
    pub image: String,
    /// The boot disk: the placement's declared floor, raised to the image's
    /// own size when that is larger, since a disk cannot be smaller than
    /// what is written onto it.
    pub disk_gb: u64,
}

/// The region a zone sits in: a zone is its region and a letter.
pub fn region(zone: &str) -> Result<&str> {
    match zone.rsplit_once('-') {
        Some((region, letter))
            if !region.is_empty()
                && letter.len() == 1
                && letter.starts_with(|c: char| c.is_ascii_lowercase()) =>
        {
            Ok(region)
        }
        _ => bail!("`{zone}` is not a zone — a zone is its region and a letter, `us-central1-a`"),
    }
}

pub fn network(cluster: &str) -> String {
    format!("{PREFIX}-{cluster}")
}

pub fn subnetwork(cluster: &str, region: &str) -> String {
    format!("{PREFIX}-{cluster}-{region}")
}

pub fn firewall(cluster: &str) -> String {
    format!("{PREFIX}-{cluster}-mesh")
}

pub fn instance(cluster: &str, host: &str) -> String {
    format!("{PREFIX}-{cluster}-{host}")
}

/// A host's name as a tofu identifier: the one character a host name may
/// carry that an identifier reads as an operator is the dash.
fn label(host: &str) -> String {
    host.replace('-', "_")
}

/// The whole document, ready to write beside a fresh state.
pub fn document(plan: &Plan<'_>) -> Result<String> {
    let network = network(plan.cluster);
    let subnetwork = subnetwork(plan.cluster, plan.region);
    let firewall = firewall(plan.cluster);

    let mut instances = Map::new();
    let mut imports = Vec::new();
    let held_names = |name: &String| {
        plan.actual.network.contains(name)
            || plan.actual.subnetworks.iter().any(|s| &s.name == name)
    };
    for held in [&network, &subnetwork, &firewall] {
        if !held_names(held) {
            continue;
        }
        let (address, id) = if held == &network {
            (
                "google_compute_network.belmont".to_string(),
                format!("projects/{}/global/networks/{network}", plan.project),
            )
        } else if held == &subnetwork {
            (
                "google_compute_subnetwork.belmont".to_string(),
                format!(
                    "projects/{}/regions/{}/subnetworks/{subnetwork}",
                    plan.project, plan.region
                ),
            )
        } else {
            (
                "google_compute_firewall.mesh".to_string(),
                format!("projects/{}/global/firewalls/{firewall}", plan.project),
            )
        };
        imports.push(json!({ "to": address, "id": id }));
    }

    for host in &plan.instances {
        let name = instance(plan.cluster, &host.host);
        let address = format!("google_compute_instance.{}", label(&host.host));
        // At the zone it is in, not the zone it is wanted in: importing a
        // machine that moved is what lets tofu replace it in one apply.
        if let Some(held) = plan.actual.instances.iter().find(|i| i.name == name) {
            imports.push(json!({
                "to": address,
                "id": format!(
                    "projects/{}/zones/{}/instances/{name}",
                    plan.project, held.zone
                ),
            }));
        }

        let mut labels = Map::new();
        labels.insert(CLUSTER.into(), plan.cluster.into());
        labels.insert(HOST.into(), host.host.as_str().into());
        labels.insert(MANAGED_BY.into(), BELMONT.into());

        instances.insert(
            label(&host.host),
            json!({
                "name": name,
                "zone": host.zone,
                "machine_type": host.machine_type,
                "labels": labels,
                "boot_disk": [{
                    "initialize_params": [{
                        "image": host.image,
                        "size": host.disk_gb,
                        "type": policy::DISK_TYPE,
                    }],
                }],
                "network_interface": [{
                    "subnetwork": "${google_compute_subnetwork.belmont.id}",
                    // policy::EXTERNAL_IP: the empty block is the ephemeral
                    // address, and it is what gives the mesh a route out.
                    "access_config": [{}],
                }],
                // Nothing here says who this machine is — the credential is
                // sealed inside the image. The serial console is what an
                // operator has when the mesh is what is broken.
                "metadata": {
                    policy::SERIAL_ENABLE: "true",
                    policy::SERIAL_LOGGING: "true",
                },
                // The UKI is unsigned, so secure boot is declared off rather
                // than left to a default that may change; the image never
                // claims SECURE_BOOT for the same reason.
                "shielded_instance_config": [{
                    "enable_secure_boot": policy::SECURE_BOOT,
                    "enable_vtpm": true,
                    "enable_integrity_monitoring": true,
                }],
                // Exactly `labels`: the provider's computed twins are not
                // configurable, and naming one of them silences nothing.
                "lifecycle": { "ignore_changes": ["labels"] },
            }),
        );
    }

    let mut document = Map::new();
    document.insert(
        "terraform".into(),
        json!({
            "required_providers": {
                "google": { "source": policy::PROVIDER_SOURCE, "version": policy::PROVIDER_VERSION },
            },
        }),
    );
    document.insert(
        "provider".into(),
        json!({
            "google": {
                "project": plan.project,
                // Left on, the provider writes a label of its own into every
                // resource — and then the import round trip is never clean.
                "add_terraform_attribution_label": policy::ATTRIBUTION_LABEL,
            },
        }),
    );
    document.insert(
        "resource".into(),
        json!({
            "google_compute_network": {
                "belmont": { "name": network, "auto_create_subnetworks": false },
            },
            "google_compute_subnetwork": {
                "belmont": {
                    "name": subnetwork,
                    "region": plan.region,
                    "network": "${google_compute_network.belmont.id}",
                    "ip_cidr_range": policy::CIDR,
                },
            },
            // policy::MESH_PROTOCOL and the shape around it: the mesh is QUIC
            // and a member's port is ephemeral, so the rule is the protocol
            // rather than a port. Nothing else is reachable: no ssh, no
            // inbound TCP at all.
            "google_compute_firewall": {
                "mesh": {
                    "name": firewall,
                    "network": "${google_compute_network.belmont.id}",
                    "direction": policy::MESH_DIRECTION,
                    "source_ranges": [policy::MESH_SOURCE],
                    "allow": [{ "protocol": policy::MESH_PROTOCOL }],
                },
            },
            "google_compute_instance": instances,
        }),
    );
    if !imports.is_empty() {
        document.insert("import".into(), Value::Array(imports));
    }

    serde_json::to_string_pretty(&Value::Object(document))
        .map(|text| text + "\n")
        .context("rendering cluster.tf.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zone_is_its_region_and_a_letter() {
        assert_eq!(region("us-central1-a").unwrap(), "us-central1");
        assert_eq!(
            region("australia-southeast1-b").unwrap(),
            "australia-southeast1"
        );
        for bad in ["us-central1", "us-central1-", "-a", ""] {
            assert!(region(bad).is_err(), "{bad} parsed as a zone");
        }
    }

    /// This module composes every name, and discovery matches the whole of
    /// one — so the naming is where scoping is decided. A prefix would not
    /// do it: cluster names nest, and `dev`'s prefix reads `dev-2`'s
    /// resources, which is a cross-cluster delete the moment a set of names
    /// licenses one.
    #[test]
    fn a_name_is_the_whole_of_what_discovery_matches() {
        for name in [
            network("dev"),
            subnetwork("dev", "us-central1"),
            firewall("dev"),
            instance("dev", "cloud-1"),
        ] {
            assert!(name.starts_with(PREFIX), "{name}");
        }
        // The nesting a prefix cannot separate, and an exact name does.
        assert_ne!(network("dev"), network("dev-2"));
        assert!(network("dev-2").starts_with(&format!("{}-", network("dev"))));
        assert_ne!(
            subnetwork("dev", "us-central1"),
            subnetwork("dev-2", "us-central1")
        );
    }

    #[test]
    fn a_host_name_becomes_a_tofu_identifier() {
        assert_eq!(label("cloud-1"), "cloud_1");
    }
}
