//! Cloud resources: rendered to OpenTofu JSON (`clusters/<c>/cloud/main.tf.json`)
//! and applied. Existence only: the relay (machine, image, DNS record) and
//! the member droplets — cloud hosts whose disk the provider supplies.
//! DigitalOcean is the one provider rendered.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::lock::manifest::{CloudDecl, Manifest, Placement, Relay};
use crate::lock::resolve::Resolved;
use crate::proc;
use crate::seed::identity::{self, Seed};

/// tofu's litter — state (resource attributes in cleartext) and the plugin
/// dir — is machine-local and never enters the data repo. The ignore ships
/// committed beside the render, so `tofu apply` drops into a covered dir.
const CLOUD_GITIGNORE: &str = "terraform.tfstate*\n.terraform/\n";

/// Write `clusters/<c>/cloud/main.tf.json`. With an owned relay, the relay's
/// resources; with none but a cloud dir already present, the empty config so
/// converge prunes what a prior render created; otherwise nothing. Provider
/// tokens come from the environment, never the repo.
pub fn commit(seed: &Seed, resolved: &Resolved, root: &Path) -> Result<Vec<PathBuf>> {
    let dir = root.join(format!("clusters/{}/cloud", resolved.lock.cluster));
    let Some(rendered) = config(
        seed,
        &resolved.manifest,
        &resolved.lock.cluster,
        dir.exists(),
    )?
    else {
        return Ok(Vec::new());
    };
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("main.tf.json");
    write_if_changed(&path, &rendered)?;
    // The ignore is a committed artifact beside the render: the ceremony
    // authors no untracked file in the data repo.
    let gitignore = dir.join(".gitignore");
    write_if_changed(&gitignore, CLOUD_GITIGNORE)?;
    Ok(vec![path, gitignore])
}

/// Write `content` to `path` only when it differs — an unchanged artifact
/// stays out of the porcelain the push commits.
fn write_if_changed(path: &Path, content: &str) -> Result<()> {
    if fs::read_to_string(path)
        .map(|old| old == content)
        .unwrap_or(false)
    {
        return Ok(());
    }
    fs::write(path, content).with_context(|| format!("writing {}", path.display()))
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

/// Apply cloud resources — a push ceremony leg. Unset `DIGITALOCEAN_TOKEN`
/// is tolerated — hosts release fine without it.
pub fn converge(resolved: &Resolved, root: &Path) -> Result<()> {
    let Some(dir) = rendered_dir(resolved, root) else {
        return Ok(());
    };
    if std::env::var_os("DIGITALOCEAN_TOKEN").is_none() {
        println!("cloud: resources declared but DIGITALOCEAN_TOKEN is unset — not converged");
        return Ok(());
    }
    apply(&dir, &[], &[])?;
    println!("cloud: converged");
    Ok(())
}

/// Ensure `host`'s droplet exists and boots with `user_data` — the enroll
/// medium. Enroll's step, never push's: the payload is session-scoped.
/// Replacement is the mechanism — a cloud re-enroll is a fresh droplet, as a
/// metal re-enroll is a wiped disk.
pub fn provision(resolved: &Resolved, root: &Path, host: &str, user_data: &str) -> Result<()> {
    let dir = rendered_dir(resolved, root)
        .with_context(|| format!("no cloud render for cluster `{}`", resolved.lock.cluster))?;
    if std::env::var_os("DIGITALOCEAN_TOKEN").is_none() {
        bail!("DIGITALOCEAN_TOKEN is unset — enrolling a cloud member creates its droplet");
    }
    let (droplet, var) = member(host);
    // The medium rides the environment, not argv: it carries the one-time
    // token, and argv is world-readable for the process's lifetime.
    apply(
        &dir,
        &[format!("-replace=digitalocean_droplet.{droplet}")],
        &[(format!("TF_VAR_{var}"), user_data.to_string())],
    )
}

/// The cloud dir when a render exists there, with tofu's working files
/// arranged: the provider lock is part of the declaration (committed); the
/// plugin dir is machine-local.
fn rendered_dir(resolved: &Resolved, root: &Path) -> Option<PathBuf> {
    let dir = root.join(format!("clusters/{}/cloud", resolved.lock.cluster));
    dir.join("main.tf.json").is_file().then_some(dir)
}

/// `tofu init` then `tofu apply` in `dir`, with apply's extra arguments and
/// environment.
fn apply(dir: &Path, extra: &[String], envs: &[(String, String)]) -> Result<()> {
    proc::run_visible(
        Command::new("tofu")
            .current_dir(dir)
            .args(["init", "-input=false"]),
        "tofu init",
    )?;
    let mut apply = Command::new("tofu");
    apply
        .current_dir(dir)
        .args(["apply", "-input=false", "-auto-approve"])
        .args(extra);
    for (k, v) in envs {
        apply.env(k, v);
    }
    proc::run_visible(&mut apply, "tofu apply")
}

/// The tofu name of `host`'s droplet resource and its user_data variable.
fn member(host: &str) -> (String, String) {
    (format!("member_{host}"), format!("member_{host}_user_data"))
}

/// Renders the cluster's cloud resources to OpenTofu JSON. Returns `None`
/// when the cluster owns no relay and declares no cloud member.
fn render(seed: &Seed, manifest: &Manifest, cluster: &str) -> Result<Option<String>> {
    let relay = match &manifest.cluster.relay {
        Some(Relay::Owned(decl)) => Some(decl),
        _ => None,
    };
    // Cloud hosts, paired with the machine each declares.
    let members: Vec<(&str, &CloudDecl)> = manifest
        .hosts
        .iter()
        .filter(|(_, d)| d.placement == Placement::Cloud)
        .filter_map(|(h, d)| d.cloud.as_ref().map(|r| (h.as_str(), r)))
        .collect();
    if relay.is_none() && members.is_empty() {
        return Ok(None);
    }

    // The provider refuses keyless machine creation; the registered key is a
    // derived fact whose private half never exists. It opens nothing.
    let operator_key = identity::operator_key(seed, cluster)?;
    let mut resource = Map::new();
    resource.insert(
        "digitalocean_ssh_key".into(),
        json!({ "operator": {
            "name": "012-operator",
            "public_key": operator_key,
        }}),
    );
    let mut images = Map::new();
    let mut droplets = Map::new();
    let mut root = Map::new();
    root.insert("terraform".into(), providers());

    if let Some(relay) = relay {
        let domain = relay.domain.as_str();
        let zone = domain.split('.').skip(1).collect::<Vec<_>>().join(".");
        // tofu identifiers must start with a letter or underscore; a zone
        // like 012.dev needs the prefix.
        let label = format!("zone_{}", zone.replace('.', "_"));
        // The image carries the whole machine, so a new image replaces the
        // machine — the relay's entire converge story.
        images.insert(
            "relay".into(),
            json!({
                "name": "012-relay",
                "url": relay.image,
                "regions": [relay.region],
            }),
        );
        droplets.insert(
            "relay".into(),
            json!({
                "name": "relay",
                "image": "${digitalocean_custom_image.relay.id}",
                "size": relay.size,
                "region": relay.region,
                "ssh_keys": ["${digitalocean_ssh_key.operator.id}"],
            }),
        );
        // The record follows the machine: the address is a reference, so a
        // replaced droplet re-points DNS by construction.
        resource.insert(
            "cloudflare_dns_record".into(),
            json!({ "relay": {
                "zone_id": format!("${{data.cloudflare_zone.{label}.zone_id}}"),
                "name": domain,
                "type": "A",
                "content": "${digitalocean_droplet.relay.ipv4_address}",
                "proxied": false,
                "ttl": 60,
            }}),
        );
        root.insert(
            "data".into(),
            json!({ "cloudflare_zone": { label: { "filter": { "name": zone } } } }),
        );
        root.insert(
            "output".into(),
            json!({ "relay": { "value": "${digitalocean_droplet.relay.ipv4_address}" } }),
        );
    }

    if !members.is_empty() {
        // Validated at parse: a cloud member requires the cluster image.
        let image = &manifest
            .cluster
            .cloud
            .as_ref()
            .context("[cluster.cloud] names no member image")?
            .image;
        let mut regions: Vec<&str> = members.iter().map(|(_, c)| c.region.as_str()).collect();
        regions.sort_unstable();
        regions.dedup();
        images.insert(
            "member".into(),
            json!({
                "name": "012-member",
                "url": image,
                "regions": regions,
            }),
        );
        let mut variables = Map::new();
        for (host, decl) in &members {
            let (droplet, var) = member(host);
            // The medium is session-scoped: enroll supplies the variable and
            // replaces the droplet; every other apply sees the default and
            // ignore_changes keeps the standing machine standing.
            variables.insert(
                var.clone(),
                json!({ "type": "string", "default": "", "sensitive": true }),
            );
            droplets.insert(
                droplet,
                json!({
                    "name": host,
                    "image": "${digitalocean_custom_image.member.id}",
                    "size": decl.size,
                    "region": decl.region,
                    "ssh_keys": ["${digitalocean_ssh_key.operator.id}"],
                    "user_data": format!("${{var.{var}}}"),
                    "lifecycle": { "ignore_changes": ["user_data"] },
                }),
            );
        }
        root.insert("variable".into(), Value::Object(variables));
    }

    resource.insert("digitalocean_custom_image".into(), Value::Object(images));
    resource.insert("digitalocean_droplet".into(), Value::Object(droplets));
    root.insert("resource".into(), Value::Object(resource));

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
            placement = "metal"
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
    fn renders_member_droplets() {
        let manifest = Manifest::parse(
            r#"
            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"
            [hosts.worker]
            system = "x86_64-linux"
            placement = "cloud"
            features = []
            [hosts.worker.cloud]
            provider = "digitalocean"
            size = "s-1vcpu-2gb"
            region = "syd1"
            "#,
        )
        .unwrap();
        let rendered = render(&seed(), &manifest, "dev").unwrap().unwrap();
        for needle in [
            "digitalocean_custom_image",
            "012-member",
            "https://example.com/member-v1.qcow2.gz",
            "member_worker",
            "${var.member_worker_user_data}",
            // The committed render carries no medium: enroll supplies the
            // variable; drift on it never replaces the machine.
            "\"default\": \"\"",
            "\"sensitive\": true",
            "ignore_changes",
            "digitalocean_ssh_key",
            "012-operator",
            "s-1vcpu-2gb",
            "syd1",
        ] {
            assert!(rendered.contains(needle), "missing {needle}");
        }
        // No relay: no DNS record, no output.
        assert!(!rendered.contains("cloudflare_dns_record"));
        assert!(!rendered.contains("\"output\""));
    }

    #[test]
    fn relay_and_members_render_side_by_side() {
        let manifest = Manifest::parse(
            r#"
            [cluster.relay]
            domain = "relay.012.dev"
            size = "s-1vcpu-2gb"
            region = "syd1"
            image = "https://example.com/relay-v1.qcow2.gz"
            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"
            [hosts.worker]
            system = "x86_64-linux"
            placement = "cloud"
            features = []
            [hosts.worker.cloud]
            provider = "digitalocean"
            size = "s-2vcpu-4gb"
            region = "sgp1"
            "#,
        )
        .unwrap();
        let rendered = render(&seed(), &manifest, "dev").unwrap().unwrap();
        for needle in [
            "012-relay",
            "cloudflare_dns_record",
            "012-member",
            "member_worker",
            "sgp1",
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
            placement = "metal"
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
            placement = "metal"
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
            placement = "metal"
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
