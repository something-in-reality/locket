//! The cloud arm: a host whose disk we cannot write is stood up from an image
//! the provider holds. Palm owns content — the artifact store, the tarball,
//! the image — which is content-addressed and idempotent by name, so the name
//! is the whole of its state and no tofu state is needed for it. Tofu owns
//! the network plane and the instances, which are relational; it runs
//! stateless, because desired comes from the lock and actual from the
//! provider, and the delta drives create and delete.

pub mod gcp;
pub mod tarball;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use protocol::Lock;
use protocol::lock::{Host, Placement};

use crate::manifest::Architecture;
use crate::resolve::Resolved;
use builder::proc;

/// The label that says a resource is palm's to reconcile, and its value.
/// Everything palm creates carries it; nothing without it is ever deleted.
pub const MANAGED_BY: &str = "managed-by";
pub const BELMONT: &str = "belmont";
/// The labels that say which cluster a resource belongs to and which host it
/// serves.
pub const CLUSTER: &str = "cluster";
pub const HOST: &str = "host";

/// What a provider serves palm above the tofu render.
///
/// The ruling's four operations are the artifact chain — ensure the store,
/// upload an artifact, ensure an image from it, and read what exists. Reading
/// is one call and all-or-nothing on purpose: the delta drives deletion as
/// well as creation, so a partial read that looked like emptiness would
/// delete a live cluster. The two deletions are here because deletion goes
/// through the API rather than tofu, which never holds state to destroy from.
pub trait Provider {
    /// The store an artifact is uploaded through. Idempotent by name.
    fn ensure_store(&self) -> Result<()>;

    /// Upload `path` into the store as `artifact`.
    fn upload(&self, artifact: &str, path: &Path) -> Result<()>;

    /// Ensure the image `spec` names exists, built from the artifact it
    /// names, and drop that artifact: the object's whole life is this call.
    fn ensure_image(&self, spec: &ImageSpec<'_>) -> Result<()>;

    /// Everything this cluster has in the provider, read whole. Fails
    /// closed: an API error, an unreadable scope or a truncated listing is an
    /// error, never an empty answer.
    fn discover(&self) -> Result<Actual>;

    fn delete_image(&self, name: &str) -> Result<()>;

    fn delete_instance(&self, instance: &Instance) -> Result<()>;
}

/// The image to ensure: its content-addressed name, the artifact it is built
/// from, and the facts a machine created from it needs.
pub struct ImageSpec<'a> {
    pub name: &'a str,
    pub artifact: &'a str,
    pub architecture: Architecture,
    pub host: &'a str,
}

/// Actual, as one read. `network` is every name palm could have created in
/// the network plane — those resources carry no labels, so they are found by
/// name; instances and images are found by label.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Actual {
    pub network: BTreeSet<String>,
    pub instances: Vec<Instance>,
    pub images: BTreeSet<String>,
}

/// One instance the provider holds, named and placed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Instance {
    pub name: String,
    pub zone: String,
}

/// A cloud host as the arm needs it: what the lock declares, and the image
/// the assembled disk's bytes name.
pub struct CloudHost<'a> {
    pub name: &'a str,
    pub fields: &'a BTreeMap<String, String>,
    pub architecture: Architecture,
    /// The disk `palm build` wrote — apply never builds one.
    pub disk: PathBuf,
    /// `belmont-<cluster>-<host>-<hash>`: the name this host and those bytes
    /// give the image everywhere.
    pub image: String,
}

/// Converge every cloud host the lock declares. The provider set is the union
/// of what the lock now declares and what the committed lock declared, so
/// dropping the last cloud host still collects what it left behind.
pub fn converge(resolved: &Resolved, images: &Path) -> Result<()> {
    let mut providers = declared(&resolved.lock);
    // Read before `Resolved::commit` overwrites it; apply refuses a dirty
    // tree, so what is on disk is what was committed.
    if let Ok(text) = fs::read_to_string(&resolved.path)
        && let Ok(committed) = Lock::parse(&text)
    {
        providers.extend(declared(&committed));
    }

    for provider in providers {
        match provider.as_str() {
            gcp::PROVIDER => gcp::converge(resolved, images)?,
            other => bail!(
                "placement names cloud `{other}` — `{}` is the provider palm implements",
                gcp::PROVIDER
            ),
        }
    }
    Ok(())
}

/// The providers a lock's hosts name.
fn declared(lock: &Lock) -> BTreeSet<String> {
    lock.hosts
        .values()
        .filter_map(|host| match &host.placement {
            Placement::Cloud { provider, .. } => Some(provider.clone()),
            Placement::Metal => None,
        })
        .collect()
}

/// The cluster's hosts placed on `provider`, each paired with the disk image
/// it is stood up from. The host and the disk's hash together name the image,
/// so the file has to be here: apply never builds, and says which
/// `palm build` to run.
pub fn hosts<'a>(
    resolved: &'a Resolved,
    provider: &str,
    images: &Path,
) -> Result<Vec<CloudHost<'a>>> {
    let mut cloud = Vec::new();
    for (name, host) in &resolved.lock.hosts {
        let Placement::Cloud {
            provider: declared,
            fields,
        } = &host.placement
        else {
            continue;
        };
        if declared != provider {
            continue;
        }
        let disk = disk(resolved, name, images)?;
        let image = ::image::Digest::of(&disk)?.name(&resolved.lock.cluster, name)?;
        cloud.push(CloudHost {
            name,
            fields,
            architecture: architecture(host)?,
            disk,
            image,
        });
    }
    Ok(cloud)
}

/// The disk `palm build` wrote for `host`, under the images directory and by
/// the name that verb gives it.
fn disk(resolved: &Resolved, host: &str, images: &Path) -> Result<PathBuf> {
    let path = images.join(format!("{host}.img"));
    if path.is_file() {
        return Ok(path);
    }
    let cluster = resolved.root.join("clusters").join(&resolved.lock.cluster);
    bail!(
        "host `{host}` is placed in the cloud and {} does not exist — apply never builds; run \
         `palm build {}/{host} --out {}`",
        path.display(),
        cluster.display(),
        path.display()
    )
}

/// The architecture a host's nix double states.
fn architecture(host: &Host) -> Result<Architecture> {
    Architecture::ALL
        .into_iter()
        .find(|a| a.linux_double() == host.system)
        .with_context(|| format!("no architecture builds `{}`", host.system))
}

/// Put `host`'s image in the provider's hands: tarball, upload, image, and
/// the object dropped on the way out. Content-addressed, so an image already
/// there is the image we would have uploaded and the whole chain is skipped.
pub fn store(provider: &dyn Provider, host: &CloudHost<'_>, actual: &Actual) -> Result<u64> {
    let raw = fs::metadata(&host.disk)
        .with_context(|| format!("sizing {}", host.disk.display()))?
        .len();
    let size = tarball::image_size(raw)?;
    if actual.images.contains(&host.image) {
        println!("{}: image {} is already stored", host.name, host.image);
        return Ok(size);
    }

    // Before the tarball: writing gigabytes and then finding out the store
    // cannot be had is the one ordering with nothing to recommend it.
    provider.ensure_store()?;

    let artifact = format!("{}.tar.gz", host.image);
    let tar = tempfile::Builder::new()
        .prefix("belmont-")
        .suffix(".tar.gz")
        .tempfile()
        .context("a scratch file for the image tarball")?;
    tarball::write(&host.disk, size, tar.path())?;

    println!("{}: uploading {artifact}", host.name);
    provider.upload(&artifact, tar.path())?;
    provider.ensure_image(&ImageSpec {
        name: &host.image,
        artifact: &artifact,
        architecture: host.architecture,
        host: host.name,
    })?;
    println!("{}: image {}", host.name, host.image);
    Ok(size)
}

/// What actual holds that desired does not name. Deletion is driven from
/// this, and only ever over what a complete read actually returned.
pub fn orphans<'a, T, K>(actual: &'a [T], desired: &BTreeSet<String>, key: K) -> Vec<&'a T>
where
    K: Fn(&T) -> &str,
{
    actual
        .iter()
        .filter(|held| !desired.contains(key(held)))
        .collect()
}

/// tofu's litter is the point of the design: state, plugins and the render
/// live in a directory that exists for one ceremony. Desired came from the
/// lock and actual from the provider, so there is nothing for a state file to
/// remember.
pub fn tofu(document: &str) -> Result<()> {
    // tofu is the operator's binary, like nix and git — said plainly here,
    // because a missing one this deep in a ceremony reads as a broken apply.
    if Command::new("tofu")
        .arg("version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_err()
    {
        bail!(
            "`tofu` is not on PATH — the cloud arm renders for opentofu, which `nix develop` carries"
        );
    }

    let dir = tempfile::tempdir().context("a scratch directory for the tofu render")?;
    fs::write(dir.path().join("cluster.tf.json"), document)
        .context("writing the rendered cluster.tf.json")?;

    let mut init = Command::new("tofu");
    init.current_dir(dir.path()).args(["init", "-input=false"]);
    // The state is thrown away every run; the provider plugin is 200 MB and
    // has no reason to be. tofu's own cache is machine-local, like the state.
    if let Some(cache) = plugin_cache() {
        init.env("TF_PLUGIN_CACHE_DIR", cache);
    }
    proc::run(&mut init, "tofu init")?;

    proc::run(
        Command::new("tofu").current_dir(dir.path()).args([
            "apply",
            "-input=false",
            "-auto-approve",
        ]),
        "tofu apply",
    )
}

/// Where tofu caches provider plugins between ceremonies.
fn plugin_cache() -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?
        .join("palm")
        .join("tofu");
    fs::create_dir_all(&cache).ok()?;
    Some(cache)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(name: &str) -> Instance {
        Instance {
            name: name.into(),
            zone: "us-central1-a".into(),
        }
    }

    /// The delta both ways: what the lock no longer names is an orphan, and
    /// what it names is left alone.
    #[test]
    fn orphans_are_what_desired_does_not_name() {
        let actual = [
            instance("belmont-dev-cloud-1"),
            instance("belmont-dev-retired"),
        ];
        let desired = BTreeSet::from(["belmont-dev-cloud-1".to_string()]);
        let orphans = orphans(&actual, &desired, |i: &Instance| i.name.as_str());
        assert_eq!(orphans, [&actual[1]]);
    }

    /// Nothing desired, everything held: the arm that decommissions a cluster
    /// whose last cloud host was dropped.
    #[test]
    fn an_empty_desired_set_orphans_everything() {
        let actual = [instance("belmont-dev-cloud-1")];
        let orphans = orphans(&actual, &BTreeSet::new(), |i: &Instance| i.name.as_str());
        assert_eq!(orphans.len(), 1);
    }

    #[test]
    fn the_double_names_the_architecture() {
        let host = |system: &str| Host {
            system: system.into(),
            placement: Placement::Metal,
            features: Vec::new(),
            settings: Vec::new(),
            users: Vec::new(),
            files: Vec::new(),
        };
        assert_eq!(
            architecture(&host("x86_64-linux")).unwrap(),
            Architecture::X86_64
        );
        assert_eq!(
            architecture(&host("aarch64-linux")).unwrap(),
            Architecture::Aarch64
        );
        assert!(architecture(&host("xtensa")).is_err());
    }
}
