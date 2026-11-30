//! What `belmont apply` brings up on a Mac for a cluster yet to run, each step only when its
//! result is absent, so a cluster that runs takes none of them.
//!
//! - [`root`]: the root seed, created when neither it nor the cluster's `cluster.lock` exists.
//! - [`here`]: the darwin host this Mac is, by its host name, or the one darwin host declared,
//!   which `apply` asks the user to confirm.
//! - [`absent`]: the guests of this Mac with no disk, which the plan shows as new.
//! - [`guests`]: once the Mac runs its system, which creates the guests' directories and their
//!   launchd daemons, each absent guest's image built, on a [`LinuxBuilder`] when nix on the Mac
//!   builds nothing for Linux, and written as its disk, which launchd boots; and the guest awaited
//!   until it answers.

use anyhow::{Context as _, Result, bail};
use identity::{Root, Seed};
use lock::{Class, Declaration};
use nix::{Config, Daemon};

use crate::apply::answers;
use crate::cluster::Cluster;
use crate::darwin;
use crate::linux_builder::{self, LinuxBuilder};
use crate::seed;
use crate::settings::Settings;

/// Reads the root seed, or creates it at the seed's path when no seed is there and the cluster
/// has no `cluster.lock`, which records the cluster under the seed it was written with.
///
/// # Errors
///
/// The seed's path unnamed, a seed missing beside a `cluster.lock`, and the seed failing to read
/// or to write.
pub(crate) fn root(settings: &Settings) -> Result<Seed<Root>> {
    let path = settings.seed()?;
    if path
        .try_exists()
        .with_context(|| format!("reading {}", path.display()))?
    {
        return settings.root();
    }
    let (name, dir) = settings.cluster()?;
    let lock = dir.join(lock::LOCK);
    if lock
        .try_exists()
        .with_context(|| format!("reading {}", lock.display()))?
    {
        bail!(
            "no root seed at {}, and {} records cluster `{name}` under the root seed it was \
             written with; name that seed with --seed or BELMONT_SEED",
            path.display(),
            lock.display()
        );
    }
    let root = seed::create(path)?;
    eprintln!(
        "created the root seed at {}: every key of cluster `{name}` derives from it",
        path.display()
    );
    Ok(root)
}

/// The darwin host of a cluster this Mac is, or may be.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Here<'a> {
    /// The host this Mac's host name names.
    Named(&'a lock::Host),
    /// The one darwin host declared, while this Mac's host name names none: `apply` asks whether
    /// this Mac is that host before it changes anything.
    Only(&'a lock::Host),
}

impl<'a> Here<'a> {
    /// Returns the host.
    pub(crate) fn host(self) -> &'a lock::Host {
        match self {
            Here::Named(host) | Here::Only(host) => host,
        }
    }
}

/// Returns the darwin host of `declaration` this Mac is: the one its host name names, or, when it
/// names none, the one darwin host declared. `None` on any machine but a Mac, and when the
/// declaration holds no darwin host or several, none of which the Mac's name names.
pub(crate) fn here(declaration: &Declaration) -> Option<Here<'_>> {
    if let Some(host) = darwin::here(declaration) {
        return Some(Here::Named(host));
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut darwin = declaration
        .hosts()
        .filter(|host| host.class() == Class::Darwin);
    match (darwin.next(), darwin.next()) {
        (Some(host), None) => Some(Here::Only(host)),
        _ => None,
    }
}

/// Returns the guests of `mac`, this Mac's host, of `declaration` whose disk is absent.
pub(crate) fn absent<'a>(declaration: &'a Declaration, mac: &lock::Host) -> Vec<&'a lock::Host> {
    declaration
        .hosts()
        .filter(|host| {
            host.guest()
                .is_some_and(|guest| guest.hypervisor() == mac.name())
        })
        .filter(|host| !build::disk(host.name()).exists())
        .collect()
}

/// Brings up `absent`, the guests of `mac`, this Mac's host, whose disk is absent, once the Mac
/// runs its system, which creates their directories and daemons: builds each guest's image
/// through `daemon`, or through a connection that names a [`LinuxBuilder`] when nix on this Mac
/// builds nothing for the guests' platform; writes each as its disk, which launchd boots; and
/// waits until each guest answers. The builder stops when the images are built; its directory is
/// deleted once every guest of this Mac has its disk and answers, and kept when a step fails, for
/// the next `apply` to start it again.
///
/// # Errors
///
/// The builder failing to start or stop, an image failing to build or write, and a guest silent
/// for the ten minutes [`answers`] waits.
pub(crate) async fn guests(
    cluster: &Cluster,
    composition: &build::Cluster<'_>,
    root: &Seed<Root>,
    mac: &lock::Host,
    absent: &[&lock::Host],
    daemon: &mut Daemon,
) -> Result<()> {
    if absent.is_empty() {
        return LinuxBuilder::discard();
    }
    let platform = mac.platform().linux();
    let builder = if Config::show()
        .await
        .context("reading nix's settings")?
        .builds(platform)
    {
        None
    } else {
        eprintln!(
            "nix on this Mac builds no {platform}; starting a Linux builder, {} MiB and {} cores, \
             from ~/{}",
            linux_builder::MEMORY,
            linux_builder::CORES,
            linux_builder::DIRECTORY
        );
        Some(LinuxBuilder::start(composition, mac.platform(), daemon).await?)
    };
    let written = images(composition, root, absent, builder.as_ref(), daemon).await;
    if let Some(builder) = builder {
        builder.stop().await?;
        eprintln!("stopped the Linux builder");
    }
    written?;

    for guest in absent {
        let id = cluster.declaration.topology().hosts()[guest.name()];
        if !answers(cluster, id).await {
            bail!(
                "host `{}` did not answer after its disk was written; its console is {}",
                guest.name(),
                build::disk(guest.name())
                    .with_file_name("console.log")
                    .display()
            );
        }
        eprintln!("host `{}` answers", guest.name());
    }
    LinuxBuilder::discard()
}

/// Builds the image of each of `guests` and writes it as the guest's disk, through `daemon`, or
/// through a connection that names `builder` when one runs.
async fn images(
    composition: &build::Cluster<'_>,
    root: &Seed<Root>,
    guests: &[&lock::Host],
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
    for guest in guests {
        let path = build::disk(guest.name());
        let built =
            crate::build::image(composition, root, guest.name(), daemon, path.clone()).await?;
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

    fn settings(infra: &Path, seed: &Path) -> Settings {
        Settings {
            infra: infra.to_owned(),
            seed: Some(seed.to_owned()),
            cluster: None,
        }
    }

    // With neither a seed nor a cluster.lock, the seed is created; a second read finds it.
    #[test]
    fn first_apply_creates_the_seed() {
        let infra = tempfile::tempdir().expect("a directory");
        fs_err::create_dir_all(infra.path().join(lock::CLUSTERS).join("dev")).expect("a cluster");
        let path = infra.path().join("seeds/root.seed");
        let created = root(&settings(infra.path(), &path)).expect("a fresh seed");
        assert!(path.exists());
        let read = root(&settings(infra.path(), &path)).expect("the seed");
        assert_eq!(created.id(), read.id());
    }

    // A cluster.lock without its seed is refused, and no seed is written.
    #[test]
    fn locked_cluster_without_its_seed_is_refused() {
        let infra = tempfile::tempdir().expect("a directory");
        let cluster = infra.path().join(lock::CLUSTERS).join("dev");
        fs_err::create_dir_all(&cluster).expect("a cluster");
        fs_err::write(cluster.join(lock::LOCK), "").expect("a cluster.lock");
        let path = infra.path().join("root.seed");
        let refused = root(&settings(infra.path(), &path)).expect_err("no seed");
        assert!(refused.to_string().contains("--seed"), "{refused}");
        assert!(!path.exists());
    }
}
