//! What `belmont apply` brings up on a Mac for a cluster yet to run, each step only when its
//! result is absent, so a cluster that runs takes none of them.
//!
//! - [`root`]: the root seed, created, as [`Seeding::Create`] allows, when neither it nor the
//!   cluster's `cluster.lock` exists.
//! - [`guests`]: once the Mac runs its system, which creates the guests' directories and their
//!   launchd daemons, each absent guest's image built, on a [`LinuxBuilder`] when the store lacks
//!   an image and nix on the Mac builds nothing for Linux, kept in the store by a garbage
//!   collector root while a guest of the Mac boots it, and written as its disk, which launchd
//!   boots; and the guest awaited until it answers.

use std::collections::BTreeSet;
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Name, Root, Seed};
use nix::{Config, Daemon, Derivation};

use crate::apply::answers;
use crate::cluster::Cluster;
use crate::darwin::Mac;
use crate::linux_builder::{self, LinuxBuilder};
use crate::seed;
use crate::settings::Settings;

/// What a missing root seed of a cluster yet to be locked becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seeding {
    /// The seed is created, as the run that brings the cluster up does.
    Create,
    /// The seed is refused, naming `belmont seed`, as `belmont plan` does.
    Refuse,
}

/// Reads the root seed, or, as `seeding` says, creates it at the seed's path when no seed is
/// there, `declared` names the cluster and its directory, and the cluster has no `cluster.lock`,
/// which records the cluster under the seed it was written with.
///
/// # Errors
///
/// The seed's path unnamed, a seed missing where no cluster is declared, beside a
/// `cluster.lock` or under [`Seeding::Refuse`], and the seed failing to read or to write.
pub(crate) fn root(
    settings: &Settings,
    declared: Option<&(Name, PathBuf)>,
    seeding: Seeding,
) -> Result<Seed<Root>> {
    let path = settings.seed()?;
    if path
        .try_exists()
        .with_context(|| format!("failed to read `{}`", path.display()))?
    {
        return settings.root();
    }
    let Some((name, dir)) = declared else {
        return settings.root();
    };
    let lock = dir.join(declaration::LOCK);
    if lock
        .try_exists()
        .with_context(|| format!("failed to read `{}`", lock.display()))?
    {
        bail!(
            "no root seed at `{}`, but lock file `{}` exists for cluster `{name}`; pass the \
             seed with `--seed`",
            path.display(),
            lock.display()
        );
    }
    if seeding == Seeding::Refuse {
        return settings.root();
    }
    let root = seed::create(&path)?;
    eprintln!(
        "created the root seed at {}; back it up: every key of cluster `{name}` derives from it",
        path.display()
    );
    Ok(root)
}

/// Brings up `absent`, the guests of `mac`, this Mac, whose disk is absent, once the Mac runs its
/// system, which creates their directories and daemons: evaluates each guest's image; builds each
/// through `daemon`, or through a connection that names a [`LinuxBuilder`] when the store lacks
/// an image and nix on this Mac builds nothing for the guests' platform; links each in
/// [`Mac::images`] as a garbage collector root; writes each as its disk, which launchd boots; and
/// waits until each guest answers. The builder stops when the images are built, and its
/// directory stays for the next start. First, on every run, removes each root in
/// [`Mac::images`] whose image none of the Mac's guests boots.
///
/// # Errors
///
/// The roots' directory failing to read or write, an image failing to evaluate, the store failing
/// to answer, the builder failing to start or stop, an image failing to build or write, and a
/// guest silent for the ten minutes [`answers`] waits.
pub(crate) async fn guests(
    cluster: &Cluster,
    flake: &build::Flake<'_>,
    root: &Seed<Root>,
    mac: &Mac<'_>,
    absent: &[&declaration::Host],
    daemon: &mut Daemon,
) -> Result<()> {
    let roots = roots(flake, mac)?;
    if absent.is_empty() {
        return Ok(());
    }
    let mut images = Vec::with_capacity(absent.len());
    let mut built = true;
    for &guest in absent {
        let image = crate::build::boot_image(flake, guest).await?;
        built &= image
            .built(daemon)
            .await
            .with_context(|| format!("failed to query the nix store for `{}`", image.out_path()))?;
        images.push((guest, image));
    }
    let platform = mac.host().platform().linux();
    let builder = if built
        || Config::show()
            .await
            .context("failed to read the nix settings")?
            .builds(platform)
    {
        None
    } else {
        eprintln!(
            "the store lacks a guest's image and nix on this Mac builds no {platform}; starting \
             a Linux builder, {} MiB, {} cores and a {} MiB disk, from ~/{}",
            linux_builder::MEMORY,
            linux_builder::CORES,
            linux_builder::DISK,
            linux_builder::DIRECTORY
        );
        Some(LinuxBuilder::start(flake, root, mac.host().platform(), daemon).await?)
    };
    let written = write(flake, root, &roots, &images, builder.as_ref(), daemon).await;
    if let Some(builder) = builder {
        builder.stop().await?;
        eprintln!("stopped the Linux builder");
    }
    written?;

    for guest in absent {
        let id = cluster.declaration.topology().hosts()[guest.name()];
        if !answers(cluster, id).await {
            bail!(
                "host `{}` did not answer; its console log is `{}`",
                guest.name(),
                build::disk(guest.name())
                    .with_file_name("console.log")
                    .display()
            );
        }
        eprintln!("host `{}` answers", guest.name());
    }
    Ok(())
}

/// Returns [`Mac::images`], the directory of the garbage collector roots of the images `mac`'s
/// guests boot, created when absent, once each link in it that names no image
/// ([`build::Flake::boot_image_name`]) a guest of `mac` boots is removed.
fn roots(flake: &build::Flake<'_>, mac: &Mac<'_>) -> Result<PathBuf> {
    let directory = mac.images()?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .with_context(|| format!("failed to create `{}`", directory.display()))?;
    let booted: BTreeSet<String> = mac
        .guests()
        .map(|guest| flake.boot_image_name(guest))
        .collect();
    for entry in fs_err::read_dir(&directory)? {
        let entry = entry?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| booted.contains(name))
        {
            fs_err::remove_file(entry.path())?;
        }
    }
    Ok(directory)
}

/// Builds each of `images`, a guest's boot image, through `daemon`, or through a connection that
/// names `builder` when one runs; links it in `roots` by its name as a garbage collector root; and
/// writes it with the guest's credential, which `root` derives, as the guest's disk.
async fn write(
    flake: &build::Flake<'_>,
    root: &Seed<Root>,
    roots: &Path,
    images: &[(&declaration::Host, Derivation<build::Image>)],
    builder: Option<&LinuxBuilder>,
    daemon: &mut Daemon,
) -> Result<()> {
    let mut connection: Daemon;
    let daemon = match builder {
        Some(builder) => {
            connection = builder.daemon().await?;
            &mut connection
        }
        None => daemon,
    };
    for (guest, image) in images {
        let path = build::disk(guest.name());
        let credential = flake.declaration().credential(root, guest)?;
        let out_link = roots.join(flake.boot_image_name(guest));
        let built =
            crate::build::image(guest, image, credential, daemon, &out_link, path.clone()).await?;
        eprintln!(
            "wrote {}: host `{}`'s disk, {built}",
            path.display(),
            guest.name()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn settings(seed: &Path) -> Settings {
        Settings {
            directory: None,
            cluster: None,
            seed: Some(seed.to_owned()),
        }
    }

    /// The cluster `dev` in the infrastructure directory `infrastructure`, created.
    fn dev(infrastructure: &Path) -> (Name, PathBuf) {
        let dir = infrastructure.join(declaration::CLUSTERS).join("dev");
        fs_err::create_dir_all(&dir).expect("a cluster");
        ("dev".parse().expect("a name"), dir)
    }

    // With neither a seed nor a cluster.lock, the seed is created; a second read finds it.
    #[test]
    fn first_apply_creates_the_seed() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let dev = dev(infrastructure.path());
        let path = infrastructure.path().join("seeds/root.seed");
        let created = root(&settings(&path), Some(&dev), Seeding::Create).expect("a fresh seed");
        assert!(path.exists());
        let read = root(&settings(&path), Some(&dev), Seeding::Refuse).expect("the seed");
        assert_eq!(created.id(), read.id());
    }

    // `plan`, which refuses to create the seed, names its path and `belmont seed`, and
    // writes none.
    #[test]
    fn plan_creates_no_seed() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let dev = dev(infrastructure.path());
        let path = infrastructure.path().join("root.seed");
        let refused = root(&settings(&path), Some(&dev), Seeding::Refuse).expect_err("no seed");
        assert_eq!(
            refused.to_string(),
            format!(
                "no root seed at `{}`; create one with `belmont seed`",
                path.display()
            )
        );
        assert!(!path.exists());
    }

    // A cluster.lock without its seed is refused, and no seed is written.
    #[test]
    fn locked_cluster_without_its_seed_is_refused() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let dev = dev(infrastructure.path());
        fs_err::write(dev.1.join(declaration::LOCK), "").expect("a cluster.lock");
        let path = infrastructure.path().join("root.seed");
        let refused = root(&settings(&path), Some(&dev), Seeding::Create).expect_err("no seed");
        assert!(refused.to_string().contains("--seed"), "{refused}");
        assert!(!path.exists());
    }
}
