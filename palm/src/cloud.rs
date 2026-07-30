//! The cloud arm: a host whose disk we cannot write is stood up from an image
//! the provider holds. Palm owns content — the artifact store, the tarball,
//! the image — which is content-addressed and idempotent by name, so the name
//! is the whole of its state and no tofu state is needed for it. Tofu owns
//! the network plane and the instances, which are relational; it runs
//! stateless, because desired comes from the lock and actual from the
//! provider.
//!
//! Desired is the lock's alone. Every field an instance is rendered from —
//! the image, the boot disk, the zone — is a committed resolution, so what
//! the provider is asked for changes when the lock changed and at no other
//! moment; discovery says only what exists, which decides imports and
//! deletions. Tofu creates and updates what the lock names, and deletion is
//! this arm's own, through the API: a ceremony that holds no state has
//! nothing to destroy from, so what the lock stopped naming is collected by
//! the delta between an exact desired set and a complete read.

pub mod gcp;
pub mod tarball;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use protocol::Lock;
use protocol::lock::{Host, Image, Placement};

use crate::manifest::{Architecture, Manifest};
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
/// delete a live cluster. The deletions are here because deletion goes
/// through the API rather than tofu: tofu creates and updates what the lock
/// names, and it never holds state to destroy what the lock stopped naming.
pub trait Provider {
    /// The store an artifact is uploaded through, in `region` — the one the
    /// cluster's hosts sit in, so the bytes never leave it. Idempotent by
    /// name.
    fn ensure_store(&self, region: &str) -> Result<()>;

    /// Upload `path` into the store as `artifact`.
    fn upload(&self, artifact: &str, path: &Path) -> Result<()>;

    /// Ensure the image `spec` names exists and is ready, built from the
    /// artifact it names, and drop that artifact: the object's whole life is
    /// this call.
    fn ensure_image(&self, spec: &ImageSpec<'_>) -> Result<()>;

    /// Everything this cluster has in the provider, read whole. Fails
    /// closed: an API error, an unreadable scope or a truncated listing is an
    /// error, never an empty answer.
    fn discover(&self) -> Result<Actual>;

    fn delete_image(&self, name: &str) -> Result<()>;

    fn delete_instance(&self, instance: &Instance) -> Result<()>;

    fn delete_firewall(&self, name: &str) -> Result<()>;

    fn delete_subnetwork(&self, subnetwork: &Subnetwork) -> Result<()>;

    fn delete_network(&self, name: &str) -> Result<()>;
}

/// The image to ensure: its content-addressed name, the artifact it is built
/// from, where it is stored, and the facts a machine created from it needs.
pub struct ImageSpec<'a> {
    pub name: &'a str,
    pub artifact: &'a str,
    pub architecture: Architecture,
    pub host: &'a str,
    /// The cluster's region — where the image's bytes live, so an instance
    /// created from it pulls its boot disk from the region it sits in.
    pub region: &'a str,
}

/// Actual, as one read. The network plane carries no labels, so it is found
/// by exact name — every name here is one this cluster's render would have
/// given, never one that merely starts like it. Instances and images carry
/// labels and are found by those.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Actual {
    /// The global plane: this cluster's network and firewall, by name.
    pub network: BTreeSet<String>,
    /// The regional plane: this cluster's subnetworks and the regions
    /// holding them. A region the lock no longer names leaves one here, and
    /// the region is how it is deleted.
    pub subnetworks: BTreeSet<Subnetwork>,
    pub instances: Vec<Instance>,
    /// Every image this cluster holds and what state it is in — only a
    /// `Ready` one can boot a machine, and every one of them is palm's to
    /// collect.
    pub images: BTreeMap<String, ImageState>,
}

/// One instance the provider holds, named and placed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Instance {
    pub name: String,
    pub zone: String,
}

/// One subnetwork the provider holds, named and placed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Subnetwork {
    pub name: String,
    pub region: String,
}

/// What an image the provider holds is. The import is a long operation with
/// an outcome, so the name existing says nothing on its own: `Ready` is the
/// only state an instance can be created from, `Pending` is an import still
/// running, and `Failed` is a name occupied by nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageState {
    Pending,
    Ready,
    Failed,
}

/// A cloud host as the arm needs it: what the lock declares for it, and the
/// image the lock records it is stood up from.
pub struct CloudHost<'a> {
    pub name: &'a str,
    pub fields: &'a BTreeMap<String, String>,
    pub architecture: Architecture,
    /// The image resolution the lock holds — the plan's whole source for
    /// this host, so a rebuild on an operator's disk moves nothing until an
    /// apply records it.
    pub image: &'a Image,
    /// The disk `palm build` wrote, in the directory `--images` named. Read
    /// only when the image has to be uploaded: apply never builds one, and an
    /// image already stored needs no artifact at all. `None` when the
    /// ceremony named no directory, which is the apply that resolves every
    /// image from the lock.
    pub disk: Option<PathBuf>,
}

/// Converge every cloud host the lock declares. The provider set is the union
/// of what the lock now declares and `prior` — the providers the lock this
/// apply authored over declared — so dropping the last cloud host still
/// collects what it left behind.
pub fn converge(
    resolved: &Resolved,
    prior: &BTreeSet<String>,
    images: Option<&Path>,
) -> Result<()> {
    let mut providers = declared(&resolved.lock);
    providers.extend(prior.iter().cloned());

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

/// Each cloud host's image, as an apply resolves it: the disk `palm build`
/// wrote when `--images` names the directory holding it, and the committed
/// resolution otherwise — so an apply that names no directory leaves the plan
/// exactly where the lock left it, and a disk the operator pointed at is the
/// one thing that moves it. The directory is named and never assumed: the
/// image's name is a ForceNew field, so a disk found by where the ceremony
/// happened to be run would replace the machine it names.
pub fn resolutions(
    cluster: &str,
    manifest: &Manifest,
    committed: &BTreeMap<String, Image>,
    images: Option<&Path>,
) -> Result<BTreeMap<String, Image>> {
    let mut resolved = BTreeMap::new();
    for (host, decl) in &manifest.nixos.hosts {
        if matches!(decl.placement, Placement::Metal) {
            continue;
        }
        let host = host.as_str();
        let built = images
            .map(|dir| dir.join(format!("{host}.img")))
            .filter(|disk| disk.is_file());
        let image = match &built {
            Some(disk) => Some(resolution(disk, cluster, host)?),
            None => committed.get(host).cloned(),
        };
        if let Some(image) = image {
            resolved.insert(host.to_string(), image);
        }
    }
    Ok(resolved)
}

/// What `disk`'s bytes resolve to: the name they give an image of themselves,
/// and the whole gigabytes that image declares.
fn resolution(disk: &Path, cluster: &str, host: &str) -> Result<Image> {
    let len = fs::metadata(disk)
        .with_context(|| format!("sizing {}", disk.display()))?
        .len();
    Ok(Image {
        name: ::image::Digest::of(disk)?.name(cluster, host)?,
        size_gb: tarball::gigabytes(len)?,
    })
}

/// Every cloud host's placement, read by the provider whose vocabulary it is
/// written in. The reading is pure and is the one `converge` plans from, so a
/// placement that cannot be planned is refused by `check` in CI rather than at
/// the ceremony.
pub fn validate(lock: &Lock) -> Result<()> {
    for (name, host) in &lock.hosts {
        let Placement::Cloud { provider, fields } = &host.placement else {
            continue;
        };
        match provider.as_str() {
            gcp::PROVIDER => gcp::placement(name, fields).map(drop)?,
            other => bail!(
                "host `{name}`: placement names cloud `{other}` — `{}` is the provider palm \
                 implements",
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

/// The cluster's hosts placed on `provider`, each paired with the image the
/// lock records it is stood up from. A cloud host the lock names no image for
/// is refused here, before anything is opened or created: the lock records
/// one from the first apply that finds a built disk, so the refusal names the
/// `palm build` that makes the next apply whole.
pub fn hosts<'a>(
    resolved: &'a Resolved,
    provider: &str,
    images: Option<&Path>,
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
        let image = host.image.as_ref().with_context(|| {
            format!(
                "host `{name}` is placed in the cloud and the lock records no image for it — \
                 apply never builds; run `palm build {}/{name} --out <dir>/{name}.img`, then \
                 `palm apply --images <dir>`",
                resolved
                    .root
                    .join("clusters")
                    .join(&resolved.lock.cluster)
                    .display(),
            )
        })?;
        cloud.push(CloudHost {
            name,
            fields,
            architecture: architecture(host)?,
            image,
            disk: images.map(|dir| dir.join(format!("{name}.img"))),
        });
    }
    Ok(cloud)
}

/// The architecture a host's nix double states.
fn architecture(host: &Host) -> Result<Architecture> {
    Architecture::ALL
        .into_iter()
        .find(|a| a.linux_double() == host.system)
        .with_context(|| format!("no architecture builds `{}`", host.system))
}

/// Put `host`'s image in the provider's hands: tarball, upload, image, and
/// the object dropped on the way out. The name is the content, so an image
/// already stored and ready is the image this would have uploaded and the
/// whole chain — the artifact on disk included — is skipped.
pub fn store(
    provider: &dyn Provider,
    host: &CloudHost<'_>,
    region: &str,
    actual: &Actual,
) -> Result<()> {
    let name = host.image.name.as_str();
    if actual.images.get(name) == Some(&ImageState::Ready) {
        println!("{}: image {name} is already stored", host.name);
        return Ok(());
    }
    // The disk is needed only from here: the lock carries the image's name
    // and size, so an apply whose image is already stored never looks for one.
    let disk = match host.disk.as_deref() {
        Some(disk) if disk.is_file() => disk,
        Some(disk) => bail!(
            "host `{}` needs image {name} stored and {} does not exist — apply never builds; \
             run the `palm build` that wrote the disk the lock records",
            host.name,
            disk.display()
        ),
        None => bail!(
            "host `{}` needs image {name} stored and this apply named no `--images` directory — \
             apply never builds; run the `palm build` that wrote the disk the lock records, then \
             apply with `--images` naming where it is",
            host.name
        ),
    };

    // Before the tarball: writing gigabytes and then finding out the store
    // cannot be had is the one ordering with nothing to recommend it.
    provider.ensure_store(region)?;

    let artifact = format!("{name}.tar.gz");
    let tar = tempfile::Builder::new()
        .prefix("belmont-")
        .suffix(".tar.gz")
        .tempfile()
        .context("a scratch file for the image tarball")?;
    tarball::write(disk, host.image.size_gb * tarball::GIGABYTE, tar.path())?;

    println!("{}: uploading {artifact}", host.name);
    provider.upload(&artifact, tar.path())?;
    provider.ensure_image(&ImageSpec {
        name,
        artifact: &artifact,
        architecture: host.architecture,
        host: host.name,
        region,
    })?;
    println!("{}: image {name}", host.name);
    Ok(())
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
            image: None,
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
