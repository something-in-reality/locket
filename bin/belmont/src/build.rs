//! `belmont build <host>`: a host's enrolment. For a NixOS host, the image a new machine boots,
//! stamped with its credential; for a darwin host, its system and its credential, with the one
//! root command that installs the credential and activates the system on the Mac.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use fs_err::os::unix::fs::OpenOptionsExt as _;
use identity::{Credential, Name, Root, Seed};
use lock::{Class, Update};
use nix::{Daemon, StorePath};

use crate::guest::GUESTS;
use crate::pin;
use crate::settings::Settings;

/// The profile nix-darwin activates a Mac's system from.
const SYSTEM_PROFILE: &str = "/nix/var/nix/profiles/system";

/// The file a Mac's host process reads its credential from, owned by root with mode 0400.
const CREDENTIAL: &str = "/etc/belmont/credential";

/// The host process's state directory on a Mac, which holds [`GUESTS`].
const STATE: &str = "/var/lib/belmont";

/// Builds what the declaration gives `host` through the local nix daemon and its remote builders,
/// by the host's class: a NixOS host's image, as [`image`] writes it, or a darwin host's system,
/// as [`darwin`] links it. Refuses when this belmont is other than the one `cluster.lock` pins,
/// which evaluates the declaration.
pub(crate) async fn run(settings: &Settings, host: &Name) -> Result<()> {
    let root = settings.root()?;
    let declaration = settings.declaration(&root, &Update::default()).await?;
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
    let class = declaration.host(host)?.class();
    let path = PathBuf::from(match class {
        Class::Darwin => format!("{host}.credential"),
        Class::Nixos => format!("{host}.raw"),
    });
    if path.exists() {
        bail!("{} exists; move it away to build another", path.display());
    }
    let mut daemon = Daemon::connect()
        .await
        .context("connecting to the local nix daemon")?;
    let cluster = build::Cluster::new(&mut daemon, &declaration)
        .await
        .context("adding the infra directory to the nix store")?;
    match class {
        Class::Darwin => darwin(&cluster, &root, host, &mut daemon, &path).await,
        Class::Nixos => {
            let image = image(&cluster, &root, host, &mut daemon, path.clone()).await?;
            println!(
                "wrote {}: {image}, with host `{host}`'s credential",
                path.display()
            );
            Ok(())
        }
    }
}

/// Builds the image `cluster` gives the NixOS host `host`, writes it with the host's credential
/// to `path`, and returns what it wrote: the image's kind and store path.
pub(crate) async fn image(
    cluster: &build::Cluster<'_>,
    root: &Seed<Root>,
    host: &Name,
    daemon: &mut Daemon,
    path: PathBuf,
) -> Result<String> {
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
    Ok(format!("{kind}, {built}"))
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
/// where the host process reads it, creates the directory of the Mac's guests' disks, runs the
/// system's `activate`, and sets the system profile to `system` once the activation succeeds, as
/// the host process's switch does.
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
        format!("install -d -m 0711 -o root -g wheel {STATE}"),
        format!("install -d -m 0770 -o root -g admin {GUESTS}"),
        format!("{system}/activate"),
        format!("nix-env --profile {SYSTEM_PROFILE} --set {system}"),
    ]
    .join(" && ");
    Ok(format!("sudo -H sh -c {}", quote(&script)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The root command is one line a shell reads as `sudo -H sh -c <script>`: the script installs
    // the credential, quoted for the shell, before it activates, so the daemon activation loads
    // finds it.
    #[test]
    fn enrolment_installs_the_credential_then_activates() {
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
            "/etc/belmont/credential && install -d -m 0711 -o root -g wheel /var/lib/belmont && \
             install -d -m 0770 -o root -g admin /var/lib/belmont/guests &&"
                .split_whitespace(),
        );
        expected.push(activate.as_str());
        expected
            .extend("&& nix-env --profile /nix/var/nix/profiles/system --set".split_whitespace());
        expected.push(system.as_str());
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
