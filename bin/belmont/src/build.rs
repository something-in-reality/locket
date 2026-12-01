//! `belmont build <HOST>`: a NixOS host's enrolment. For a host on a machine of its own, the
//! image the machine boots, stamped with its credential; for a guest, that image written as its
//! disk where its hypervisor's service boots it. A darwin host boots no image: `belmont apply` on
//! its Mac makes the Mac that host.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use declaration::Class;
use identity::{Credential, Name};
use nix::{Daemon, Derivation, FlakeRef, StorePath};

use crate::locked;
use crate::settings::Settings;

/// Builds the image the declaration gives the NixOS host `host` through the local nix daemon and
/// its remote builders, and writes it, as [`image`] does, at a guest's disk on its hypervisor or
/// at `./<host>.raw`. Refuses a darwin host, and an image whose file exists.
pub(crate) async fn run(settings: &Settings, host: &Name) -> Result<()> {
    let root = settings.root()?;
    let (infrastructure, declaration) = settings.declaration(&root)?;
    let belmont = locked::belmont(declaration.belmont())?;
    let declared = declaration.host(host)?;
    let path = match (declared.class(), declared.guest()) {
        (Class::Darwin, _) => {
            bail!("cannot build an image of Mac `{host}`; run `belmont apply` on it")
        }
        (Class::Nixos, Some(_)) => build::disk(host),
        (Class::Nixos, None) => PathBuf::from(format!("{host}.raw")),
    };
    if path.exists() {
        bail!("`{}` already exists; move it away", path.display());
    }
    if let Some(guest) = declared.guest()
        && path.parent().is_some_and(|directory| !directory.is_dir())
    {
        bail!(
            "directory `{}` not found; run `belmont build {host}` on `{}`",
            path.parent().unwrap_or(&path).display(),
            guest.hypervisor()
        );
    }
    let (mut daemon, flake) = flake(&infrastructure, &declaration, &belmont).await?;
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
/// infrastructure directory `infrastructure` with `belmont` its belmont, and adds it and the
/// infrastructure directory to the daemon's store.
async fn flake<'a>(
    infrastructure: &Path,
    declaration: &'a declaration::Declaration,
    belmont: &FlakeRef,
) -> Result<(Daemon, build::Flake<'a>)> {
    let mut daemon = Daemon::connect()
        .await
        .context("failed to connect to the nix daemon")?;
    let flake = build::Flake::new(&mut daemon, declaration, infrastructure, belmont)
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
