//! `belmont build <host>`: a host's enrolment. For a NixOS host, the image a new machine boots,
//! stamped with its credential; for a guest, that image written as its disk where its
//! hypervisor's service boots it; for a darwin host, its system and its credential, with the one
//! root command that installs the credential and activates the system on the Mac.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use fs_err::os::unix::fs::OpenOptionsExt as _;
use identity::{Credential, Name, Root, Seed};
use lock::{Class, Update};
use nix::{Daemon, StorePath};

use crate::settings::Settings;

/// The profile nix-darwin activates a Mac's system from.
const SYSTEM_PROFILE: &str = "/nix/var/nix/profiles/system";

/// The file a Mac's host process reads its credential from, owned by root with mode 0400.
const CREDENTIAL: &str = "/etc/belmont/credential";

/// Builds what the declaration gives `host` through the local nix daemon and its remote builders:
/// a darwin host's system, as [`darwin`] links it, a guest's image at its disk on its hypervisor,
/// or a NixOS host's image at `./<host>.raw`, as [`image`] writes each. Refuses when the file it
/// writes exists.
pub(crate) async fn run(settings: &Settings, host: &Name) -> Result<()> {
    let root = settings.root()?;
    let declaration = settings.flake(&root, &Update::default()).await?;
    let declared = declaration.host(host)?;
    let path = match (declared.class(), declared.guest()) {
        (Class::Darwin, _) => PathBuf::from(format!("{host}.credential")),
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
    let mut daemon = Daemon::connect()
        .await
        .context("connecting to the local nix daemon")?;
    let cluster = build::Cluster::new(&mut daemon, &declaration)
        .await
        .context("adding the infra directory to the nix store")?;
    if declared.class() == Class::Darwin {
        return darwin(&cluster, &root, host, &mut daemon, &path).await;
    }
    let built = image(&cluster, &root, host, &mut daemon, path.clone()).await?;
    let kind = if declaration.boots_own_image(declared) {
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

/// Builds the image `cluster` gives the NixOS host `host`, writes it with the host's credential
/// to `path`, through a temporary file in its directory, and returns the image's store path.
async fn image(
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

/// Builds the system `cluster` gives the darwin host `name` and links it at `./<name>` as a
/// garbage collector root, writes the host's credential to `credential` with mode 0600, and
/// prints the root command that enrols the Mac.
async fn darwin(
    cluster: &build::Cluster<'_>,
    root: &Seed<Root>,
    name: &Name,
    daemon: &mut Daemon,
    credential: &Path,
) -> Result<()> {
    let host = cluster.declaration().host(name)?;
    let minted = cluster.declaration().credential(root, host)?;
    let link = PathBuf::from(name.as_str());
    let system = cluster
        .system(host)
        .await
        .with_context(|| format!("evaluating the system of host `{name}`"))?
        .build(daemon, &link)
        .await
        .with_context(|| format!("building the system of host `{name}`"))?;
    println!(
        "linked {}: host `{name}`'s system, {system}",
        link.display()
    );
    write_credential(&minted, credential)
        .with_context(|| format!("writing {}", credential.display()))?;
    println!("wrote {}: host `{name}`'s credential", credential.display());
    let credential = std::path::absolute(credential)?;
    println!(
        "enrol `{name}`: run on the Mac\n{}",
        enrolment(&credential, system.store_path())?
    );
    Ok(())
}

/// Writes `credential` to a new file at `path`, readable and writable by its owner alone.
fn write_credential(credential: &Credential, path: &Path) -> Result<()> {
    let mut file = fs_err::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(&credential.to_bytes())?;
    file.sync_all()?;
    Ok(())
}

/// Returns the one root command that enrols a Mac: it installs the credential at `credential`
/// where the host process reads it, sets the system profile to `system`, and runs the system's
/// `activate`, in the order of `darwin-rebuild switch` and of the host process's switch. The
/// system's activation creates every directory the host process and its guests need.
fn enrolment(credential: &Path, system: &StorePath) -> Result<String> {
    let quote = |word: &str| {
        shlex::try_quote(word)
            .map(String::from)
            .with_context(|| format!("quoting `{word}` for the shell"))
    };
    let credential = quote(&credential.to_string_lossy())?;
    let system = quote(&system.to_string())?;
    let script = [
        String::from("install -d -m 0755 -o root -g wheel /etc/belmont"),
        format!("install -m 0400 -o root -g wheel {credential} {CREDENTIAL}"),
        format!("nix-env --profile {SYSTEM_PROFILE} --set {system}"),
        format!("{system}/activate"),
    ]
    .join(" && ");
    Ok(format!("sudo -H sh -c {}", quote(&script)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The root command is one line a shell reads as `sudo -H sh -c <script>`: the script installs
    // the credential, quoted for the shell, then sets the system profile and activates, so the
    // daemon activation loads finds the credential.
    #[test]
    fn enrolment_installs_the_credential_then_switches() {
        let system: StorePath = "/nix/store/00000000000000000000000000000000-darwin-system-26.11"
            .parse()
            .expect("a store path");
        let credential = Path::new("/Users/someone/my infra/laptop.credential");
        let command = enrolment(credential, &system).expect("a command");
        let words = shlex::split(&command).expect("shell words");
        assert_eq!(words.len(), 5, "{command}");
        assert_eq!(words[..4], ["sudo", "-H", "sh", "-c"], "{command}");
        let system = system.to_string();
        let activate = format!("{system}/activate");
        let mut expected: Vec<&str> = "install -d -m 0755 -o root -g wheel /etc/belmont && \
             install -m 0400 -o root -g wheel"
            .split_whitespace()
            .collect();
        expected.push("/Users/someone/my infra/laptop.credential");
        expected.extend(
            "/etc/belmont/credential && nix-env --profile /nix/var/nix/profiles/system --set"
                .split_whitespace(),
        );
        expected.push(system.as_str());
        expected.push("&&");
        expected.push(activate.as_str());
        let script = shlex::split(&words[4]).expect("the script's words");
        assert_eq!(script, expected);
    }

    #[test]
    fn credential_is_written_once_for_its_owner_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("laptop.credential");
        let root = Seed::<Root>::generate();
        let names = identity::Names {
            cluster: "dev".parse().expect("a name"),
            host: "laptop".parse().expect("a name"),
        };
        let log = root.child(&names.cluster).child(&names.host).id();
        let credential = Credential::new(&root, names, log, None);
        write_credential(&credential, &path).expect("the credential");
        let mode = fs_err::metadata(&path)
            .expect("the file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let read = Credential::read(&path).expect("a credential");
        assert_eq!(read.seed().id(), credential.seed().id());
        assert!(write_credential(&credential, &path).is_err());
    }
}
