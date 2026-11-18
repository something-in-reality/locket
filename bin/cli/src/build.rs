//! `belmont build <host>`: the image a new machine for a host boots, stamped with its credential.

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use identity::Name;
use nix::Daemon;

use crate::pin;
use crate::settings::Settings;

/// Builds the image the declaration gives `host` through the local nix daemon, and writes it with
/// the host's credential to `<host>.raw` in the current directory. Refuses when this belmont is
/// other than the one `cluster.lock` pins, which evaluates the declaration.
pub(crate) async fn run(settings: &Settings, host: &Name) -> Result<()> {
    let path = PathBuf::from(format!("{host}.raw"));
    if path.exists() {
        bail!("{} exists; move it away to build another", path.display());
    }
    let root = settings.root()?;
    let declaration = settings.declaration(&root, &BTreeSet::new()).await?;
    let pinned = &declaration.belmont().locked;
    match pin::belmont(&declaration.belmont().reference) {
        Some(own) if own.locked == *pinned => {}
        Some(own) => bail!(
            "this belmont is {}, and cluster.lock pins belmont {pinned}; build with the belmont \
             cluster.lock pins (`nix run '{pinned}#belmont' -- build {host}`), or move the pin to \
             this one with `belmont apply`",
            own.locked
        ),
        None => bail!(
            "this belmont was built outside belmont's flake, and cluster.lock pins belmont \
             {pinned}; build with `nix run '{pinned}#belmont' -- build {host}`"
        ),
    }
    let declared = declaration.host(host)?.clone();
    let credential = declaration.credential(&root, &declared)?;
    let mut daemon = Daemon::connect()
        .await
        .context("connecting to the local nix daemon")?;
    let cluster = build::Cluster::new(&mut daemon, declaration)
        .await
        .context("adding the infra directory to the nix store")?;
    let image = cluster
        .boot_image(&declared)
        .await
        .with_context(|| format!("evaluating the image of host `{host}`"))?;
    let kind = if cluster.boots_own_image(&declared) {
        format!("host `{host}`'s own image")
    } else {
        format!("the generic {} image", declared.platform())
    };
    let out_link = tempfile::tempdir()?;
    let image = image
        .build(&mut daemon, &out_link.path().join("image"))
        .await
        .with_context(|| format!("building the image of host `{host}`"))?;
    let stamped = path.clone();
    let built = image.store_path().clone();

    tokio::task::spawn_blocking(move || image.stamp(&credential, stamped))
        .await?
        .with_context(|| format!("writing {}", path.display()))?;
    println!(
        "wrote {}: {kind}, {built}, with host `{host}`'s credential",
        path.display()
    );
    Ok(())
}
