//! `locket image [LOCKET/]HOST`: the disk a NixOS host on a machine of its own boots, the image the
//! host boots stamped with its credential ([`Disks::write`]), at `<locket>/<host>.raw` below
//! locket's cache directory ([`settings::cache`]). Every other host is created elsewhere
//! ([`crate::create`]), and the refusal names where.

use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt as _;

use anyhow::{Context as _, Result, bail};
use declaration::Machine;
use nix::Daemon;

use crate::create::Disks;
use crate::settings::{self, HostRef, Settings};

/// Builds the image the declaration gives `host`, a NixOS host on a machine of its own, through
/// the local nix daemon and its remote builders, writes it with the host's credential at
/// `<locket>/<host>.raw` below locket's cache directory, in place of the one written before, and
/// prints its path. The image holds the host's seed, so it and its directories are the user's
/// alone. Refuses a Mac, a guest and a cloud host, each naming the run that creates it.
pub(crate) async fn run(settings: &Settings, host: &HostRef) -> Result<()> {
    let root = settings::root()?;
    let infrastructure = settings.top()?;
    let (locket, file) = settings.locket_of(&infrastructure, host)?;
    let declaration = settings::open(&file, &root)?;
    let host = &host.host;
    let declared = declaration.host(host)?;
    match declared.machine() {
        Machine::Own(platform) if platform.is_darwin() => {
            bail!(crate::Help::new(
                format!("failed to build disk of Mac `{host}`"),
                "run `locket deploy` on it"
            ))
        }
        Machine::Own(_) => {}
        Machine::Guest(guest) => bail!(crate::Help::new(
            format!("failed to build disk of guest `{host}`"),
            format!(
                "run `locket deploy` on its hypervisor `{}`",
                guest.hypervisor()
            )
        )),
        Machine::Cloud(_) => bail!(crate::Help::new(
            format!("failed to build disk of cloud host `{host}`"),
            "run `locket deploy`"
        )),
    }
    let directory = settings::cache()?.join(locket.as_str());
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .with_context(|| format!("failed to create `{}`", directory.display()))?;
    let path = directory.join(format!("{host}.raw"));
    // An image not written before is nothing to replace.
    if let Err(error) = fs_err::remove_file(&path)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    let mut daemon = Daemon::connect(Daemon::SOCKET)
        .await
        .context("failed to connect to the nix daemon")?;
    let flake = build::Flake::new(&mut daemon, &declaration, &infrastructure)
        .await
        .context("failed to lock the locket's flake")?;
    let built = Disks::new(&flake, &root)
        .write(declared, &mut daemon, &path)
        .await?;
    let kind = if build::boots_own_image(&declaration, declared) {
        format!("image of host `{host}`")
    } else {
        format!("base {} image", declared.platform())
    };
    eprintln!("wrote {kind}, {built}");
    println!("{}", path.display());
    Ok(())
}
