//! A Mac brought in: `deploy` run on a Mac that the files name as a host, whose kernel has never
//! published its status, makes it that host.
//!
//! [`brought_in`] decides it, a pure function of the files, the [`Machine`] and the hosts that
//! have published their status. On the deploy's consent, [`bring_in`] builds the host's system
//! here, then as root through `sudo` writes the host's credential where the kernel's daemon reads
//! it ([`Credential::DARWIN_PATH`]), sets the system profile and activates the system
//! ([`commands`]), each program run through the machine's programs. The activation loads the
//! launchd daemon `locket`, which starts the kernel with the credential; the declaration is handed
//! to it as to any host that keeps none.

use std::collections::BTreeSet;

use identity::{Credential, Host};
use kernel::Command;
use manifest::{Class, Locket};
use schema::Name;
use schema::kernel::Status;
use schema::nix::{Derivation, StorePath};

use crate::deploy::Refusal;
use crate::nix::{self, program};
use crate::{Line, Machine, Mark};

/// The system profile a Mac boots and runs.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// Returns the host of `locket` that `machine` is brought in as: the host of its name, a Mac a
/// person brings, which `reported`, the hosts whose kernel has published its status, lacks.
/// `None` where `locket` states no such host.
///
/// # Errors
///
/// Returns [`Refusal::Platform`] where `machine` is not of the platform the files state of that
/// host.
pub(crate) fn brought_in<'a>(
    locket: &'a Locket,
    machine: &Machine,
    reported: &BTreeSet<Name>,
) -> Result<Option<&'a Name>, Refusal> {
    let Some((name, host)) = locket.hosts.get_key_value(machine.name.as_str()) else {
        return Ok(None);
    };
    let brought = Class::from(host.platform) == Class::Darwin
        && host.machine.is_none()
        && !reported.contains(name);
    if !brought {
        return Ok(None);
    }
    if host.platform.as_str() != machine.system {
        return Err(Refusal::Platform {
            host: name.clone(),
            stated: host.platform,
            machine: machine.system.clone(),
        });
    }
    Ok(Some(name))
}

/// Returns the host of `machine`'s name where its kernel has published its status on `log`: the
/// one of [`brought_in`]'s `reported` that it reads.
///
/// # Errors
///
/// Returns the log's error.
pub(crate) async fn reported(
    log: &log::Log,
    machine: &Machine,
) -> Result<BTreeSet<Name>, log::Error> {
    let Ok(name) = machine.name.parse::<Name>() else {
        return Ok(BTreeSet::new());
    };
    let status = log.topic::<Status>().get(&name).await?;
    Ok(status.map(|_| name).into_iter().collect())
}

/// Returns the commands that bring this Mac in on `system`, each as root through `sudo`: the
/// host's credential written from standard input at [`Credential::DARWIN_PATH`], in a directory
/// root alone reads; the system profile set to `system`; and `system` activated.
#[must_use]
pub(crate) fn commands(system: &StorePath) -> [Command; 3] {
    let write = [
        "/bin/sh",
        "-c",
        "umask 077 && /bin/mkdir -p \"${0%/*}\" && /bin/cat >\"$0\"",
        Credential::<Host>::DARWIN_PATH,
    ]
    .map(str::to_owned);
    let set = [
        format!("{system}/sw/bin/nix-env"),
        "--profile".to_owned(),
        PROFILE.to_owned(),
        "--set".to_owned(),
        system.to_string(),
    ];
    let activate = [format!("{system}/activate")];
    [
        program("sudo", write),
        program("sudo", set),
        program("sudo", activate),
    ]
}

/// Brings `machine` in on the system of `derivation`, under `credential`: builds it, then runs
/// each of [`commands`] through the machine's programs, the credential on the standard input of
/// the first. Returns the system.
///
/// # Errors
///
/// Returns nix's error where a program does not start or exits unsuccessfully, or the build
/// prints no store path.
pub(crate) async fn bring_in(
    machine: &Machine,
    derivation: &Derivation,
    credential: &[u8],
) -> Result<StorePath, nix::Error> {
    let system = machine.nix().build(derivation).await?;
    let [write, set, activate] = commands(&system);
    nix::run(&*machine.proc, write, credential).await?;
    nix::run(&*machine.proc, set, &[]).await?;
    nix::run(&*machine.proc, activate, &[]).await?;
    Ok(system)
}

/// Returns the line of `host` as it is brought in.
pub(crate) fn bringing(host: &Name) -> Line {
    let text = format!("{host}: building its system, then activating it through sudo");
    Line::new(Mark::Working, text)
}

/// Returns the line of `host` brought in on `system`, or why it was not.
pub(crate) fn brought(host: &Name, brought: &Result<StorePath, nix::Error>) -> Line {
    match brought {
        Ok(system) => Line::new(Mark::Done, format!("{host}: brought in on {system}")),
        Err(error) => Line::new(
            Mark::Failed,
            format!("{host}: not brought in: {}", schema::Report::new(error)),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use manifest::{Locket, Read};
    use schema::declaration::Platform;
    use schema::test::LAPTOP;

    use super::brought_in;
    use crate::{Machine, Refusal, Release};

    /// The canonical locket's `locket.toml`, in which `laptop` is a Mac a person brings.
    const LOCKET: &str = include_str!("../../../tests/locket/locket.toml");

    #[test]
    fn a_mac_is_brought_in_only_on_its_platform() {
        let table: toml::Table = LOCKET.parse().expect("the locket's TOML");
        let stated = serde_json::to_value(table).expect("JSON");
        let read = Read {
            file: "locket.toml".into(),
            stated,
        };
        let locket = Locket::parse("test", &read).expect("the locket");
        let release = Release {
            components: PathBuf::new(),
            flake: None,
        };
        let mac = Machine {
            name: "laptop".into(),
            system: "aarch64-darwin".into(),
            ..Machine::this(release, PathBuf::new())
        };
        let linux = Machine {
            system: "aarch64-linux".into(),
            ..mac.clone()
        };
        let (none, reported) = (BTreeSet::new(), BTreeSet::from([LAPTOP]));
        assert_matches!(brought_in(&locket, &mac, &none), Ok(Some(host)) if *host == LAPTOP);
        assert_matches!(
            brought_in(&locket, &linux, &none),
            Err(Refusal::Platform { host, stated: Platform::Aarch64Darwin, machine })
                if host == LAPTOP && machine == "aarch64-linux"
        );
        assert_matches!(brought_in(&locket, &mac, &reported), Ok(None));
    }
}
