//! `belmont build <host>`: the image a new machine for a NixOS host boots, stamped with its
//! credential, or a darwin host's system.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Name, Root, Seed};
use nix::Daemon;

use crate::pin;
use crate::settings::Settings;

/// The profile nix-darwin activates a Mac's system from.
const SYSTEM_PROFILE: &str = "/nix/var/nix/profiles/system";

/// Builds what the declaration gives `host` through the local nix daemon and its remote builders:
/// a NixOS host's image, as [`image`] writes it, or a darwin host's system, as [`darwin`] links
/// it. Refuses when this belmont is other than the one `cluster.lock` pins, which evaluates the
/// declaration.
pub(crate) async fn run(settings: &Settings, host: &Name) -> Result<()> {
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
    let darwin_host = declaration
        .darwin_hosts()
        .find(|declared| declared.name() == host)
        .cloned();
    let path = PathBuf::from(match darwin_host {
        Some(_) => host.to_string(),
        None => format!("{host}.raw"),
    });
    if darwin_host.is_none() && path.exists() {
        bail!("{} exists; move it away to build another", path.display());
    }
    let mut daemon = Daemon::connect()
        .await
        .context("connecting to the local nix daemon")?;
    let cluster = build::Cluster::new(&mut daemon, &declaration)
        .await
        .context("adding the infra directory to the nix store")?;
    match darwin_host {
        Some(declared) => darwin(&cluster, &declared, &mut daemon, &path).await,
        None => image(&cluster, &root, host, &mut daemon, path).await,
    }
}

/// Builds the image `cluster` gives the NixOS host `host`, and writes it with the host's
/// credential to `path`.
async fn image(
    cluster: &build::Cluster<'_>,
    root: &Seed<Root>,
    host: &Name,
    daemon: &mut Daemon,
    path: PathBuf,
) -> Result<()> {
    let declared = cluster.declaration().host(host)?;
    let credential = cluster.declaration().credential(root, declared)?;
    let image = cluster
        .boot_image(declared)
        .await
        .with_context(|| format!("evaluating the image of host `{host}`"))?;
    let kind = if cluster.declaration().boots_own_image(declared) {
        format!("host `{host}`'s own image")
    } else {
        format!("the base {} image", declared.platform())
    };
    let out_link = tempfile::tempdir()?;
    let image = image
        .build(daemon, &out_link.path().join("image"))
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

/// Returns the line that says the darwin host `host` places none of the `secrets` its imports
/// hold, when they hold one: secrets are for NixOS hosts, which hold a seed to open them.
pub(crate) fn secrets_left_out(host: &Name, secrets: usize) -> Option<String> {
    let secrets = match secrets {
        0 => return None,
        1 => String::from("1 secret is"),
        secrets => format!("{secrets} secrets are"),
    };
    Some(format!(
        "`{host}` is a darwin host: {secrets} not placed there; secrets are for NixOS hosts"
    ))
}

/// Builds the system `cluster` gives the darwin host `host`, links it at `path` as a garbage
/// collector root, and prints the command that activates it on the Mac: what nix-darwin's
/// `darwin-rebuild switch` runs once it has built a system. Standard error names the secrets the
/// host leaves out ([`secrets_left_out`]).
async fn darwin(
    cluster: &build::Cluster<'_>,
    host: &lock::darwin::Host,
    daemon: &mut Daemon,
    path: &Path,
) -> Result<()> {
    let name = host.name();
    if let Some(left_out) = secrets_left_out(name, host.secrets().len()) {
        eprintln!("{left_out}");
    }
    let system = cluster
        .darwin_system(host)
        .await
        .with_context(|| format!("evaluating the system of host `{name}`"))?
        .build(daemon, path)
        .await
        .with_context(|| format!("building the system of host `{name}`"))?;
    println!(
        "linked {}: host `{name}`'s system, {system}",
        path.display()
    );
    println!(
        "activate it on `{name}`: sudo -H nix-env --profile {SYSTEM_PROFILE} --set {system} && \
         sudo {system}/activate"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // A darwin host whose imports hold no secret says nothing; one that leaves secrets out is
    // named with how many.
    #[test]
    fn secrets_left_out_names_the_host_and_how_many() {
        let laptop: Name = "laptop".parse().expect("a name");
        assert_eq!(secrets_left_out(&laptop, 0), None);
        assert_eq!(
            secrets_left_out(&laptop, 1).as_deref(),
            Some(
                "`laptop` is a darwin host: 1 secret is not placed there; secrets are for NixOS \
                 hosts"
            )
        );
        assert_eq!(
            secrets_left_out(&laptop, 3).as_deref(),
            Some(
                "`laptop` is a darwin host: 3 secrets are not placed there; secrets are for \
                 NixOS hosts"
            )
        );
    }
}
