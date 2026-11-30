//! `belmont build <host>`: a NixOS host's enrolment. For a host on a machine of its own, the
//! image the machine boots, stamped with its credential; for a guest, that image written as its
//! disk where its hypervisor's service boots it. A darwin host boots no image: `belmont apply` on
//! its Mac makes the Mac that host.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use build::Update;
use identity::{Name, Root, Seed};
use lock::Class;
use nix::{Daemon, FlakeRef, StorePath};

use crate::locked;
use crate::settings::Settings;

/// Builds the image the declaration gives the NixOS host `host` through the local nix daemon and
/// its remote builders, and writes it, as [`image`] does, at a guest's disk on its hypervisor or
/// at `./<host>.raw`. Refuses a darwin host, and an image whose file exists.
pub(crate) async fn run(settings: &Settings, host: &Name) -> Result<()> {
    let root = settings.root()?;
    let declaration = settings.declaration(&root)?;
    let belmont = locked::belmont(declaration.belmont())?;
    let declared = declaration.host(host)?;
    let path = match (declared.class(), declared.guest()) {
        (Class::Darwin, _) => bail!(
            "host `{host}` is a darwin host, which boots no image; `belmont apply` on its Mac \
             makes the Mac that host"
        ),
        (Class::Nixos, Some(_)) => build::disk(host),
        (Class::Nixos, None) => PathBuf::from(format!("{host}.raw")),
    };
    if path.exists() {
        bail!("{} exists; move it away to build another", path.display());
    }
    if let Some(guest) = declared.guest()
        && path.parent().is_some_and(|directory| !directory.is_dir())
    {
        bail!(
            "{} is no directory: run `belmont build {host}` on its hypervisor `{}`, whose system \
             creates it at activation",
            path.parent().unwrap_or(&path).display(),
            guest.hypervisor()
        );
    }
    let (mut daemon, cluster) = composition(settings, &declaration, &belmont).await?;
    let built = image(&cluster, &root, host, &mut daemon, path.clone()).await?;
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

/// Connects to the local nix daemon, locks the cluster's flake of `declaration` in the infra
/// directory `settings` names with `belmont` its belmont, and adds it and the infra directory to
/// the daemon's store.
async fn composition<'a>(
    settings: &Settings,
    declaration: &'a lock::Declaration,
    belmont: &FlakeRef,
) -> Result<(Daemon, build::Cluster<'a>)> {
    let mut daemon = Daemon::connect()
        .await
        .context("connecting to the local nix daemon")?;
    let cluster = build::Cluster::new(
        &mut daemon,
        declaration,
        &settings.infra,
        belmont,
        &Update::default(),
    )
    .await
    .context(
        "locking the cluster's flake and adding it and the infra directory to the nix store",
    )?;
    Ok((daemon, cluster))
}

/// Builds the image `cluster` gives the NixOS host `host`, writes it with the host's credential
/// to `path`, through a temporary file in its directory, and returns the image's store path.
pub(crate) async fn image(
    cluster: &build::Cluster<'_>,
    root: &Seed<Root>,
    host: &Name,
    daemon: &mut Daemon,
    path: PathBuf,
) -> Result<StorePath> {
    let declared = cluster.declaration().host(host)?;
    let credential = cluster.declaration().credential(root, declared)?;
    let image = cluster
        .boot_image(declared)
        .await
        .with_context(|| format!("evaluating the image of host `{host}`"))?;
    let out_link = tempfile::tempdir()?;
    let image = image
        .build(daemon, &out_link.path().join("image"))
        .await
        .with_context(|| format!("building the image of host `{host}`"))?;
    let built = image.store_path().clone();
    let stamped = path.clone();
    tokio::task::spawn_blocking(move || image.stamp(&credential, stamped))
        .await?
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(built)
}
