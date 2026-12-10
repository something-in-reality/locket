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
pub fn brought_in<'a>(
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
pub fn commands(system: &StorePath) -> [Command; 3] {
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
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use expect_test::expect;
    use futures::FutureExt as _;
    use kernel::{Directories, SystemProc};

    use super::*;
    use crate::{Kernels, Release};

    fn stated(hosts: &str) -> Locket {
        let stated: serde_json::Value =
            serde_json::from_str(hosts).expect("the hosts as nix reads them");
        let stated = serde_json::json!({ "locket": { "name": "home" }, "hosts": stated });
        let read = manifest::Read {
            file: manifest::Files::LOCKET.to_owned(),
            stated,
        };
        let lockets = BTreeMap::from([("home".to_owned(), read)]);
        let files = manifest::Files::parse(&lockets, [("accounts/hypervisor/mac.toml", "")], [])
            .expect("the files");
        files.locket(None).expect("the locket").clone()
    }

    fn machine(name: &str, system: &str) -> Machine {
        let kernels: Kernels = Arc::new(|_, _, _, _, _| {
            async { Err(anyhow::anyhow!("no kernel in this test")) }.boxed()
        });
        Machine {
            name: name.to_owned(),
            system: system.to_owned(),
            proc: Arc::new(SystemProc),
            directories: Directories {
                root: "/".into(),
                state: "/state".into(),
            },
            release: Release {
                components: "/release".into(),
                images: Some("/images".into()),
            },
            kernels,
        }
    }

    /// The host `mac`, a Mac, and `exeter`.
    const HOSTS: &str = r#"{
        "mac": { "platform": "aarch64-darwin", "roles": [], "modules": [], "users": [] },
        "exeter": { "platform": "x86_64-linux", "roles": ["log"], "modules": [], "users": [] }
    }"#;

    // A Mac the files name as a host it brings, whose kernel has never published its status, is
    // brought in; one that has published, or that a provider makes, or a host of another class
    // or name, is not.
    #[test]
    fn a_mac_named_as_a_host_whose_kernel_never_reported_is_brought_in() {
        let locket = stated(HOSTS);
        let mac = machine("mac", "aarch64-darwin");
        let none = BTreeSet::new();
        let brought = brought_in(&locket, &mac, &none).expect("no refusal");
        assert_eq!(brought.map(Name::as_str), Some("mac"));
        let reported = BTreeSet::from([Name::from_static("mac")]);
        assert_eq!(
            brought_in(&locket, &mac, &reported).expect("no refusal"),
            None
        );
        let exeter = machine("exeter", "x86_64-linux");
        assert_eq!(
            brought_in(&locket, &exeter, &none).expect("no refusal"),
            None
        );
        let other = machine("laptop", "aarch64-darwin");
        assert_eq!(
            brought_in(&locket, &other, &none).expect("no refusal"),
            None
        );
        let made = stated(
            r#"{ "mac": { "platform": "aarch64-darwin", "roles": [], "modules": [], "users": [],
                 "machine": { "hypervisor": { "account": "mac", "cpus": "4" } } } }"#,
        );
        assert_eq!(brought_in(&made, &mac, &none).expect("no refusal"), None);
    }

    // A machine named as a Mac host it is to be brought in as, of another platform, is refused.
    #[test]
    fn a_machine_of_another_platform_named_as_a_mac_host_is_refused() {
        let locket = stated(HOSTS);
        for system in ["x86_64-darwin", "x86_64-linux"] {
            let refused = brought_in(&locket, &machine("mac", system), &BTreeSet::new());
            assert!(
                matches!(&refused, Err(Refusal::Platform { host, machine, .. })
                    if host.as_str() == "mac" && machine == system),
                "{refused:?}"
            );
        }
    }

    // A Mac's credential is written, its profile set and its system activated, each as root
    // through `sudo`.
    #[test]
    fn a_mac_s_credential_is_written_its_profile_set_and_its_system_activated_through_sudo() {
        let system: StorePath = "/nix/store/00000000000000000000000000000000-darwin-system"
            .parse()
            .expect("a store path");
        let shown: Vec<String> = commands(&system)
            .into_iter()
            .map(|command| {
                std::iter::once(command.program)
                    .chain(command.arguments)
                    .collect::<Vec<_>>()
                    .join(" ")
                    .replace(&system.0, "<system>")
            })
            .collect();
        expect![[r#"
            [
                "sudo /bin/sh -c umask 077 && /bin/mkdir -p \"${0%/*}\" && /bin/cat >\"$0\" /Library/Application Support/locket/locket",
                "sudo <system>/sw/bin/nix-env --profile /nix/var/nix/profiles/system --set <system>",
                "sudo <system>/activate",
            ]
        "#]]
        .assert_debug_eq(&shown);
    }
}
