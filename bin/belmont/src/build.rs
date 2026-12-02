//! `belmont build <HOST>`: the disk a NixOS host on a machine of its own boots, the image the
//! host boots stamped with its credential ([`Disks::write`]), at `./<host>.raw`. Every other host
//! is created elsewhere ([`crate::create`]), and the refusal names where.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use declaration::Machine;
use identity::Name;
use nix::Daemon;

use crate::create::Disks;
use crate::settings::Settings;

/// Builds the image the declaration gives `host`, a NixOS host on a machine of its own, through
/// the local nix daemon and its remote builders, and writes it with the host's credential at
/// `./<host>.raw`. Refuses a Mac, a guest and a cloud host, each naming the run that creates it,
/// and a file already there.
pub(crate) async fn run(settings: &Settings, host: &Name) -> Result<()> {
    let root = settings.root()?;
    let (infrastructure, declaration) = settings.declaration(&root)?;
    let declared = declaration.host(host)?;
    match declared.machine() {
        Machine::Own(platform) if platform.is_darwin() => {
            bail!("cannot build a disk of Mac `{host}`; run `belmont apply` on it")
        }
        Machine::Own(_) => {}
        Machine::Guest(guest) => bail!(
            "cannot build a disk of guest `{host}`; run `belmont apply` on its hypervisor `{}`",
            guest.hypervisor()
        ),
        Machine::Cloud(_) => bail!(
            "cannot build a disk of cloud host `{host}`; run `belmont apply`, which creates its \
             instance"
        ),
    }
    let path = PathBuf::from(format!("{host}.raw"));
    if path.exists() {
        bail!("`{}` already exists; move it away", path.display());
    }
    let mut daemon = Daemon::connect(Daemon::SOCKET)
        .await
        .context("failed to connect to the nix daemon")?;
    let flake = build::Flake::new(&mut daemon, &declaration, &infrastructure)
        .await
        .context("failed to lock the cluster flake")?;
    let built = Disks::new(&flake, &root)
        .write(declared, &mut daemon, &path)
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
