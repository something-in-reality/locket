//! `belmont build <host>`: the image a new machine for a host boots, stamped with its credential.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use identity::Name;
use nix::{Daemon, Tree};

use crate::settings::Settings;

/// Builds the image the declaration gives `host` through the local nix daemon, and writes it with
/// the host's credential to `<host>.raw` in the current directory.
pub(crate) async fn run(settings: &Settings, host: &Name) -> Result<()> {
    let path = PathBuf::from(format!("{host}.raw"));
    if path.exists() {
        bail!("{} exists; move it away to build another", path.display());
    }
    let root = settings.root()?;
    let mut daemon = Daemon::connect()
        .await
        .context("connecting to the local nix daemon")?;
    let directory = lock::directory(&settings.infra)
        .with_context(|| format!("reading {}", settings.infra.display()))?;
    let tree = Tree::add(&mut daemon, &directory)
        .await
        .context("adding the infra directory to the nix store")?;
    let (name, _) = settings.cluster()?;
    let cluster = build::Cluster::new(tree, &name).context("run `belmont lock` first")?;
    let declared = cluster.declaration().host(host)?;
    let image = cluster
        .boot_image(declared)
        .await
        .with_context(|| format!("evaluating the image of host `{host}`"))?;
    let kind = if image.out_path() == cluster.image(declared).await?.out_path() {
        format!("host `{host}`'s own image")
    } else {
        format!("the generic {} image", declared.platform())
    };
    let credential = cluster.declaration().credential(&root, declared)?;
    let out_link = tempfile::tempdir()?;
    let image = image
        .build(&mut daemon, &out_link.path().join("image"))
        .await
        .with_context(|| format!("building the image of host `{host}`"))?;
    let stamped = path.clone();
    tokio::task::spawn_blocking(move || image.stamp(&credential, stamped))
        .await?
        .with_context(|| format!("writing {}", path.display()))?;
    println!(
        "wrote {}: {kind}, with host `{host}`'s credential",
        path.display()
    );
    Ok(())
}
