//! A Mac brought in: `deploy` run on a Mac that the files name as a host, whose kernel has never
//! published its status, makes it that host.
//!
//! [`brought_in`] decides it, a pure function of the files, this [`Machine`] and the hosts that
//! have published their status. On the deploy's consent, [`bring_in`] builds the host's system
//! here, then as root through `sudo` writes the host's credential where the kernel's daemon reads
//! it ([`Credential::DARWIN_PATH`]), sets the system profile and activates the system
//! ([`commands`]), each program run through the machine's [`Proc`]. The activation loads the
//! launchd daemon `locket`, which starts the kernel with the credential; the declaration is handed
//! to it as to any host that keeps none. The host's system is no build of the deploy's: its
//! derivation is published as every other is, and a builder of its platform, the Mac's own once
//! it runs, realises it from what its store holds and records the run; `nix-darwin` on it then
//! publishes that it runs the system.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use identity::{Credential, Host};
use kernel::{Command, Proc, Process};
use manifest::{Class, Locket};
use schema::Name;
use schema::deploy::Derivation;
use schema::kernel::Status;
use schema::nix::StorePath;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::deploy::Refusal;
use crate::render::{Line, Mark};
use crate::send::newest;

/// The system profile a Mac boots and runs.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The most lines of a program's standard error its failure carries.
const LINES: usize = 10;

/// The machine the command runs on: its name, its platform, and its programs.
#[derive(Clone)]
pub struct Machine {
    /// Its name: the first label of its node name, in lower case.
    pub name: String,
    /// Nix's system of it: `aarch64-darwin`.
    pub system: String,
    /// Runs its programs.
    pub proc: Arc<dyn Proc>,
}

impl Machine {
    /// Returns the machine this process runs on, which runs its programs as the kernel's `proc`
    /// does.
    #[must_use]
    pub fn this() -> Machine {
        let uname = rustix::system::uname();
        let nodename = uname.nodename().to_string_lossy();
        let name = nodename.split('.').next().unwrap_or_default();
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            os => os,
        };
        Machine {
            name: name.to_ascii_lowercase(),
            system: format!("{}-{os}", std::env::consts::ARCH),
            proc: Arc::new(kernel::SystemProc),
        }
    }
}

impl fmt::Debug for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Machine")
            .field("name", &self.name)
            .field("system", &self.system)
            .finish_non_exhaustive()
    }
}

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
) -> std::result::Result<BTreeSet<Name>, log::Error> {
    let Ok(name) = machine.name.parse::<Name>() else {
        return Ok(BTreeSet::new());
    };
    let status = newest::<Status>(log, name.as_str()).await?;
    Ok(status.map(|_| name).into_iter().collect())
}

/// Returns the command that builds the system of `derivation` and prints its path.
#[must_use]
pub fn build(derivation: &Derivation) -> Command {
    let output = format!("{}^out", derivation.path);
    let arguments = [
        "--extra-experimental-features",
        "nix-command",
        "build",
        "--no-link",
        "--print-out-paths",
        &output,
    ];
    program("nix", arguments.map(str::to_owned))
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

/// Brings this machine in on the system of `derivation`, under `credential`: runs [`build`], then
/// each of [`commands`], through `proc`, the credential on the standard input of the first.
/// Returns the system.
///
/// # Errors
///
/// Returns an error where a program does not start or exits unsuccessfully, with the last lines
/// it wrote to standard error, and where the build prints no store path.
pub(crate) async fn bring_in(
    proc: &dyn Proc,
    derivation: &Derivation,
    credential: &[u8],
) -> Result<StorePath> {
    let printed = run(proc, build(derivation), &[]).await?;
    let printed = String::from_utf8_lossy(&printed);
    let first = printed.lines().next().unwrap_or_default();
    let system: StorePath = first
        .parse()
        .with_context(|| format!("the build printed no store path: `{first}`"))?;
    let [write, set, activate] = commands(&system);
    run(proc, write, credential).await?;
    run(proc, set, &[]).await?;
    run(proc, activate, &[]).await?;
    Ok(system)
}

/// Returns the line of the plan that brings in `host`.
pub(crate) fn planned(host: &Name) -> Line {
    let text = format!("bring in {host}: this Mac, its system built and activated here");
    Line::new(Mark::New, text)
}

/// Returns the line of `host` as it is brought in.
pub(crate) fn bringing(host: &Name) -> Line {
    let text = format!("{host}: building its system, then activating it through sudo");
    Line::new(Mark::Working, text)
}

/// Returns the line of `host` brought in on `system`, or why it was not.
pub(crate) fn brought(host: &Name, brought: &Result<StorePath>) -> Line {
    match brought {
        Ok(system) => Line::new(Mark::Done, format!("{host}: brought in on {system}")),
        Err(error) => Line::new(Mark::Failed, format!("{host}: not brought in: {error:#}")),
    }
}

/// Returns the command that runs `program` with `arguments`.
fn program(program: &str, arguments: impl IntoIterator<Item = String>) -> Command {
    Command {
        program: program.to_owned(),
        arguments: arguments.into_iter().collect(),
        environment: Vec::new(),
        directory: None,
    }
}

/// Runs `command` through `proc` to its end, `input` written to its standard input; returns what
/// it wrote to standard output.
///
/// # Errors
///
/// Returns an error where it does not start, or exits unsuccessfully, with the last lines it
/// wrote to standard error.
async fn run(proc: &dyn Proc, command: Command, input: &[u8]) -> Result<Vec<u8>> {
    let shown = std::iter::once(&command.program)
        .chain(&command.arguments)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    let Process {
        mut stdin,
        mut stdout,
        mut stderr,
        status,
    } = proc
        .spawn(command)
        .with_context(|| format!("failed to run `{shown}`"))?;
    let fed = async move {
        stdin.write_all(input).await?;
        stdin.shutdown().await
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (fed, read, _) = tokio::join!(
        fed,
        stdout.read_to_end(&mut out),
        stderr.read_to_end(&mut err)
    );
    let code = status
        .await
        .with_context(|| format!("failed to wait for `{shown}`"))?;
    if code != 0 {
        let err = String::from_utf8_lossy(&err);
        let lines: Vec<&str> = err.lines().filter(|line| !line.trim().is_empty()).collect();
        let last = lines[lines.len().saturating_sub(LINES)..].join("\n");
        return Err(anyhow!(last).context(format!("`{shown}` exited with status {code}")));
    }
    fed.with_context(|| format!("failed to write to `{shown}`"))?;
    read.with_context(|| format!("failed to read `{shown}`"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Mutex;

    use expect_test::expect;
    use schema::provider::machine::Platform;

    use super::*;

    const SYSTEM: &str = "/nix/store/00000000000000000000000000000000-darwin-system-26.11";

    fn stated(hosts: &str) -> Locket {
        let text = format!("[locket]\nname = \"home\"\n{hosts}");
        let files = manifest::Files::parse([(manifest::Files::LOCKET, text.as_str())], [])
            .expect("the files");
        files.locket(None).expect("the locket").clone()
    }

    fn machine(name: &str, system: &str) -> Machine {
        Machine {
            name: name.to_owned(),
            system: system.to_owned(),
            proc: Arc::new(Ran::default()),
        }
    }

    fn derivation() -> Derivation {
        Derivation {
            path: "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-darwin-system-26.11.drv".into(),
            platform: Platform::Aarch64Darwin,
        }
    }

    /// A command run, and what it was fed.
    type Run = (String, Vec<u8>);

    /// The programs of a stand-in machine: each command run, with what it was fed; the build
    /// prints [`SYSTEM`], and `fails` exits 1 with a line of standard error.
    #[derive(Debug, Default, Clone)]
    struct Ran {
        ran: Arc<Mutex<Vec<Run>>>,
        fails: Option<&'static str>,
    }

    impl Proc for Ran {
        fn spawn(&self, command: Command) -> io::Result<Process> {
            let shown = std::iter::once(command.program)
                .chain(command.arguments)
                .collect::<Vec<_>>()
                .join(" ");
            let code = i32::from(self.fails.is_some_and(|fails| shown.contains(fails)));
            let stdout = if shown.starts_with("nix ") {
                format!("{SYSTEM}\n")
            } else {
                String::new()
            };
            let (stdin, mut fed) = tokio::io::duplex(1 << 16);
            let ran = Arc::clone(&self.ran);
            Ok(Process {
                stdin: Box::pin(stdin),
                stdout: Box::pin(io::Cursor::new(stdout.into_bytes())),
                stderr: Box::pin(io::Cursor::new(b"error: no space left\n".to_vec())),
                status: Box::pin(async move {
                    let mut input = Vec::new();
                    fed.read_to_end(&mut input).await?;
                    ran.lock().expect("the record").push((shown, input));
                    Ok(code)
                }),
            })
        }
    }

    // A Mac the files name as a host it brings, whose kernel has never published its status, is
    // brought in; one that has published, or that a provider makes, or a host of another class
    // or name, is not.
    #[test]
    fn a_mac_named_as_a_host_whose_kernel_never_reported_is_brought_in() {
        let locket = stated(
            "[hosts.mac]\nplatform = \"aarch64-darwin\"\nroles = []\nmodules = []\nusers = []\n\
             [hosts.exeter]\nplatform = \"x86_64-linux\"\nroles = [\"store\"]\nmodules = []\nusers = []\n",
        );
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
            "[hosts.mac]\nplatform = \"aarch64-darwin\"\nroles = []\nmodules = []\nusers = []\n\
             machine = { hypervisor = { cpus = \"4\" } }\n",
        );
        assert_eq!(brought_in(&made, &mac, &none).expect("no refusal"), None);
    }

    // A machine named as a Mac host it is to be brought in as, of another platform, is refused.
    #[test]
    fn a_machine_of_another_platform_named_as_a_mac_host_is_refused() {
        let locket = stated(
            "[hosts.mac]\nplatform = \"aarch64-darwin\"\nroles = []\nmodules = []\nusers = []\n",
        );
        for system in ["x86_64-darwin", "x86_64-linux"] {
            let refused = brought_in(&locket, &machine("mac", system), &BTreeSet::new());
            assert!(
                matches!(&refused, Err(Refusal::Platform { host, machine, .. })
                    if host.as_str() == "mac" && machine == system),
                "{refused:?}"
            );
        }
    }

    // A Mac is built with nix, then its credential written, its profile set and its system
    // activated, each as root through `sudo`.
    #[test]
    fn a_mac_is_built_then_its_credential_written_profile_set_and_system_activated_through_sudo() {
        let system: StorePath = SYSTEM.parse().expect("a store path");
        let shown: Vec<String> = std::iter::once(build(&derivation()))
            .chain(commands(&system))
            .map(|command| {
                std::iter::once(command.program)
                    .chain(command.arguments)
                    .collect::<Vec<_>>()
                    .join(" ")
                    .replace(SYSTEM, "<system>")
            })
            .collect();
        expect![[r#"
            [
                "nix --extra-experimental-features nix-command build --no-link --print-out-paths /nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-darwin-system-26.11.drv^out",
                "sudo /bin/sh -c umask 077 && /bin/mkdir -p \"${0%/*}\" && /bin/cat >\"$0\" /Library/Application Support/locket/locket",
                "sudo <system>/sw/bin/nix-env --profile /nix/var/nix/profiles/system --set <system>",
                "sudo <system>/activate",
            ]
        "#]]
        .assert_debug_eq(&shown);
    }

    // The bring-in runs each program in turn through the machine's programs, the credential on
    // the standard input of the one that writes it, and returns the system built.
    #[tokio::test]
    async fn the_bring_in_runs_each_program_through_proc_the_credential_on_standard_input() {
        let ran = Ran::default();
        let system = bring_in(&ran, &derivation(), b"credential")
            .await
            .expect("brought in");
        assert_eq!(system.0, SYSTEM);
        let ran = ran.ran.lock().expect("the record").clone();
        let fed: Vec<(usize, &[u8])> = ran
            .iter()
            .enumerate()
            .filter(|(_, (_, input))| !input.is_empty())
            .map(|(at, (_, input))| (at, input.as_slice()))
            .collect();
        assert_eq!(ran.len(), 4);
        assert_eq!(fed, [(1, b"credential".as_slice())]);
    }

    // A program that fails ends the bring-in; no later program runs.
    #[tokio::test]
    async fn a_failed_program_ends_the_bring_in_and_no_later_one_runs() {
        let ran = Ran {
            fails: Some("nix-env"),
            ..Ran::default()
        };
        let brought = bring_in(&ran, &derivation(), b"credential").await;
        assert!(brought.is_err(), "the profile is not set");
        assert_eq!(ran.ran.lock().expect("the record").len(), 3);
    }
}
