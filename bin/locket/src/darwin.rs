//! Installing locket on a Mac: running `deploy` on a Mac that the files list as a host, and whose
//! kernel has never published a status, installs that host on it.
//!
//! [`brought_in`] decides this as a pure function of the files, the [`Machine`] and the hosts
//! that have published a status. Once the deploy is confirmed, [`bring_in`] builds the host's
//! system on this machine, then, as root through `sudo`, writes the host's credential to the path
//! the kernel's daemon reads it from ([`Credential::DARWIN_PATH`]), sets the system profile and
//! activates the system ([`commands`]). Each program runs through the machine's programs. The
//! activation loads the launchd daemon `locket`, which starts the kernel with the credential; the
//! kernel then receives the declaration like any host that has none stored.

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

/// The system profile that a Mac boots and runs.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// Returns the host of `locket` to install on the machine named `machine`, whose nix system is
/// `system`. This is the host with the machine's name, if it is a Mac that a person provides and
/// it is not in `reported`, the set of hosts whose kernel has published a status. Returns `None`
/// if `locket` declares no such host.
///
/// # Errors
///
/// Returns [`Refusal::Platform`] if `system` is not the platform the files configure for that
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

/// Returns the commands that install `system` on this Mac, each run as root through `sudo`. The
/// first writes the host's credential from standard input to [`Credential::DARWIN_PATH`], in a
/// directory only root can read. The second sets the system profile to `system`, and the third
/// activates `system`.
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

/// Activates `system` on `machine` with `credential`, running each of [`commands`] through the
/// machine's programs and passing the credential on the standard input of the first.
///
/// # Errors
///
/// Returns a [`nix::Error`] if a program fails to start or exits unsuccessfully.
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

/// Returns the line printed after `host` is installed on this Mac with `system`, or after the
/// installation fails.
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

    /// The canonical locket's `locket.toml`, in which `laptop` is a Mac that a person provides.
    const LOCKET: &str = schema::test::FILE;

    #[test]
    fn a_mac_is_brought_in_only_on_its_platform() {
        let table: toml::Table = LOCKET.parse().expect("the locket's TOML");
        let mut stated = serde_json::to_value(table).expect("JSON");
        stated["hosts"]["cloud"]["machine"] =
            serde_json::json!({ "vendor": "google-cloud", "account": "acme", "settings": {} });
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
