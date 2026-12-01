//! `belmont build <HOST>`: a NixOS host's enrolment. For a host on a machine of its own, the
//! image the machine boots, stamped with its credential; for a guest, that image written as its
//! disk where its hypervisor's service boots it. A darwin host boots no image: `belmont apply` on
//! its Mac makes the Mac that host. [`Disks`] gives `apply` a cloud host's image the same way,
//! as the disk its instance is created from.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use declaration::{Class, Machine};
use futures_util::future::LocalBoxFuture;
use identity::{Credential, Name, Root, Seed};
use nix::{Daemon, Derivation, StorePath};

use crate::settings::Settings;

/// The boot disks of a cluster's cloud hosts: each host's image, which `flake` gives, built
/// through a connection of its own to the local nix daemon and its remote builders, and stamped
/// with the host's credential, which `root` derives.
#[derive(Debug)]
pub(crate) struct Disks<'a> {
    flake: &'a build::Flake<'a>,
    root: &'a Seed<Root>,
}

impl<'a> Disks<'a> {
    /// Returns the disks of the hosts of `flake`, under `root`.
    pub(crate) fn new(flake: &'a build::Flake<'a>, root: &'a Seed<Root>) -> Self {
        Disks { flake, root }
    }

    /// Returns `host`'s boot disk, open, as [`image`] writes it in a temporary directory, which
    /// is removed before it returns.
    async fn stamped(&self, host: &str) -> Result<File> {
        let declaration = self.flake.declaration();
        let host = declaration.host(&host.parse()?)?;
        let boot = boot_image(self.flake, host).await?;
        let credential = declaration.credential(self.root, host)?;
        let mut daemon = Daemon::connect()
            .await
            .context("failed to connect to the local nix daemon")?;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("disk.raw");
        let out_link = directory.path().join("image");
        image(
            host,
            &boot,
            credential,
            &mut daemon,
            &out_link,
            path.clone(),
        )
        .await?;
        let disk = OpenOptions::new().read(true).write(true).open(&path)?;
        Ok(disk)
    }
}

impl provision::Images for Disks<'_> {
    fn disk<'b>(
        &'b self,
        host: &'b str,
    ) -> LocalBoxFuture<'b, Result<File, Box<dyn std::error::Error + Send + Sync>>> {
        Box::pin(async move {
            self.stamped(host)
                .await
                .map_err(|error| format!("{error:#}").into())
        })
    }
}

/// Builds the image the declaration gives the NixOS host `host` through the local nix daemon and
/// its remote builders, and writes it, as [`image`] does, at a guest's disk on its hypervisor or
/// at `./<host>.raw`. Refuses a darwin host, and an image whose file exists.
pub(crate) async fn run(settings: &Settings, host: &Name) -> Result<()> {
    let root = settings.root()?;
    let (infrastructure, declaration) = settings.declaration(&root)?;
    let declared = declaration.host(host)?;
    let path = match (declared.class(), declared.machine()) {
        (Class::Darwin, _) => {
            bail!("cannot build an image of Mac `{host}`; run `belmont apply` on it")
        }
        (Class::Nixos, Machine::Guest(_)) => build::disk(host),
        (Class::Nixos, _) => PathBuf::from(format!("{host}.raw")),
    };
    if path.exists() {
        bail!("`{}` already exists; move it away", path.display());
    }
    if let Machine::Guest(guest) = declared.machine()
        && path.parent().is_some_and(|directory| !directory.is_dir())
    {
        bail!(
            "directory `{}` not found; run `belmont build {host}` on `{}`",
            path.parent().unwrap_or(&path).display(),
            guest.hypervisor()
        );
    }
    let (mut daemon, flake) = flake(&infrastructure, &declaration).await?;
    let boot_image = boot_image(&flake, declared).await?;
    let credential = declaration.credential(&root, declared)?;
    let out_link = tempfile::tempdir()?;
    let built = image(
        declared,
        &boot_image,
        credential,
        &mut daemon,
        &out_link.path().join("image"),
        path.clone(),
    )
    .await?;
    let kind = if build::boots_own_image(&declaration, declared) {
        format!("host `{host}`'s own image")
    } else {
        format!("the base {} image", declared.platform())
    };
    println!(
        "wrote {}: {kind}, {built}, with host `{host}`'s credential",
        path.display()
    );
    Ok(())
}

/// Connects to the local nix daemon, locks the cluster's flake of `declaration` in the
/// declaration `infrastructure`, and adds it and the
/// declaration to the daemon's store.
async fn flake<'a>(
    infrastructure: &Path,
    declaration: &'a declaration::Declaration,
) -> Result<(Daemon, build::Flake<'a>)> {
    let mut daemon = Daemon::connect()
        .await
        .context("failed to connect to the nix daemon")?;
    let flake = build::Flake::new(&mut daemon, declaration, infrastructure)
        .await
        .context("failed to lock the cluster flake")?;
    Ok((daemon, flake))
}

/// Evaluates the image a new machine for the NixOS host `host` boots, which `flake` gives.
pub(crate) async fn boot_image(
    flake: &build::Flake<'_>,
    host: &declaration::Host,
) -> Result<Derivation<build::Image>> {
    flake
        .boot_image(host)
        .await
        .with_context(|| format!("failed to evaluate the image of host `{}`", host.name()))
}

/// Builds `image`, the [`boot_image`] of the NixOS host `host`, through `daemon`, links it at
/// `out_link` as a garbage collector root, writes it with `credential`, the host's, to `path`,
/// through a temporary file in its directory, and returns the image's store path.
pub(crate) async fn image(
    host: &declaration::Host,
    image: &Derivation<build::Image>,
    credential: Credential,
    daemon: &mut Daemon,
    out_link: &Path,
    path: PathBuf,
) -> Result<StorePath> {
    let image = image
        .build(daemon, out_link)
        .await
        .with_context(|| format!("failed to build the image of host `{}`", host.name()))?;
    let built = image.store_path().clone();
    let stamped = path.clone();
    tokio::task::spawn_blocking(move || image.stamp(&credential, stamped))
        .await?
        .with_context(|| format!("failed to write `{}`", path.display()))?;
    Ok(built)
}
