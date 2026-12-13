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
use schema::nix::StorePath;

use crate::Machine;
use crate::deploy::Refusal;
use crate::line::Line;
use crate::nix::{self, program};

/// The system profile a Mac boots and runs.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// Returns the host of `locket` that the machine named `machine`, of nix's system `system`, is
/// brought in as: the host of its name, a Mac a person brings, which `reported`, the hosts whose
/// kernel has published its status, lacks. `None` where `locket` states no such host.
///
/// # Errors
///
/// Returns [`Refusal::Platform`] where `system` is not the platform the files state of that
/// host.
pub(crate) fn brought_in<'a>(
    locket: &'a Locket,
    machine: &str,
    system: &str,
    reported: &BTreeSet<Name>,
) -> Result<Option<&'a Name>, Refusal> {
    let Some((name, host)) = locket.hosts.get_key_value(machine) else {
        return Ok(None);
    };
    let brought = Class::from(host.platform) == Class::Darwin
        && host.machine.is_none()
        && !reported.contains(name);
    if !brought {
        return Ok(None);
    }
    if host.platform.as_str() != system {
        return Err(Refusal::Platform {
            host: name.clone(),
            stated: host.platform,
            machine: system.to_owned(),
        });
    }
    Ok(Some(name))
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

/// Activates `system` on `machine` under `credential`: runs each of [`commands`] through the
/// machine's programs, with the credential on the standard input of the first.
///
/// # Errors
///
/// Returns nix's error where a program does not start or exits unsuccessfully.
pub(crate) async fn activate(
    machine: &Machine,
    system: &StorePath,
    credential: &[u8],
) -> Result<(), nix::Error> {
    let [write, set, activate] = commands(system);
    nix::run(&*machine.proc, write, credential).await?;
    nix::run(&*machine.proc, set, &[]).await?;
    nix::run(&*machine.proc, activate, &[]).await?;
    Ok(())
}

/// Returns the line printed once `host` is installed on this Mac with `system`, or failed to be.
pub(crate) fn installed(host: &Name, installed: &Result<StorePath, nix::Error>) -> Line {
    match installed {
        Ok(system) => Line::status("Installed", format!("{host} on this Mac ({system})")),
        Err(error) => Line::error(format!(
            "failed to install {host} on this Mac: {}",
            schema::Report::new(error)
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeSet;

    use manifest::{Locket, Read};
    use schema::declaration::Platform;
    use schema::test::LAPTOP;

    use super::brought_in;
    use crate::Refusal;

    /// The canonical locket's `locket.toml`, in which `laptop` is a Mac a person brings.
    const LOCKET: &str = schema::test::FILE;

    #[test]
    fn a_mac_is_brought_in_only_on_its_platform() {
        let table: toml::Table = LOCKET.parse().expect("the locket's TOML");
        let stated = serde_json::to_value(table).expect("JSON");
        let read = Read {
            file: "locket.toml".into(),
            stated,
        };
        let locket = Locket::parse("test", &read).expect("the locket");
        let (none, reported) = (BTreeSet::new(), BTreeSet::from([LAPTOP]));
        let (mac, linux) = ("aarch64-darwin", "aarch64-linux");
        assert_matches!(brought_in(&locket, "laptop", mac, &none), Ok(Some(host)) if *host == LAPTOP);
        assert_matches!(
            brought_in(&locket, "laptop", linux, &none),
            Err(Refusal::Platform { host, stated: Platform::Aarch64Darwin, machine })
                if host == LAPTOP && machine == "aarch64-linux"
        );
        assert_matches!(brought_in(&locket, "laptop", mac, &reported), Ok(None));
    }
}
