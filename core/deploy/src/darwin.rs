//! [`brought_in`] and [`bring_in`]: the host `deploy` on a Mac brings in, this machine where it
//! is a host of the locket that has not reported, and how: its system built here, one switch to
//! the system, whose activation creates the daemon's state directory, and its credential written
//! there, where the daemon reads it ([`Credential::DARWIN_PATH`]), each as root through `sudo`.
//! The system's daemon, which launchd starts again until the credential is in place, then
//! converges the Mac.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};
use declaration::Locket;
use identity::{Credential, Host, Name, Root, Seed};
use nix::{Building, Daemon, Platform, System};

use crate::evaluate::{Declared, EXISTING, Evaluated};
use crate::plan;
use crate::render::{Detail, Line, Live, Mark, Table};

/// Returns the host of `declared` that `deploy` brings in on this machine, named `nodename` on
/// `platform`: the host of that name on a Mac of that platform whose machine is [`EXISTING`] and
/// that has not reported on the log ([`provider::Host::reported`]), as where no store host
/// answered.
#[must_use]
pub fn brought_in<'d>(
    declared: &'d Declared,
    nodename: &str,
    platform: Platform,
) -> Option<&'d Name> {
    let (name, host) = declared
        .hosts
        .iter()
        .find(|(name, _)| name.as_str() == nodename)?;
    let reported = (declared.required.hosts.get(name)).and_then(|host| host.reported);
    let mac = platform.is_darwin() && host.platform == platform && host.kind == EXISTING;
    (mac && reported != Some(true)).then_some(name)
}

/// Brings this machine in as host `name` of `locket` under `root`, whose system `evaluated`
/// declares: builds the system through nix's daemon at `nix`, held by an out-link in `dir`, then,
/// with `live`'s region cleared, runs [`commands`], which `sudo` may ask a password for on the
/// terminal, the credential on the standard input of the one that installs it. A bar in
/// `live`'s `table` shows it; returns its line.
///
/// # Errors
///
/// A host outside `locket`, its credential failing to derive, the system failing to build, and
/// a command failing to run or exiting unsuccessfully.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn bring_in(
    locket: &Locket,
    root: &Seed<Root>,
    nix: &Path,
    dir: &Path,
    name: &Name,
    evaluated: &Evaluated,
    live: &Live,
    table: Table,
) -> Result<Line> {
    let credential = locket.credential(root, locket.host(name)?)?;
    let mut bar = live.bar(table, &name.as_str().into(), "building its system");
    let mut daemon = Daemon::connect(nix)
        .await
        .context("failed to connect to nix's daemon")?;
    let (link, mut shown) = (dir.join(name.as_str()), Shown::default());
    let built = evaluated.derivation.build(&mut daemon, &link, |building| {
        bar.step(&shown.with(building));
    });
    let system = built.await.context("failed to build the system")?;
    bar.phase("switching");
    live.suspend(|| switch(&system, &credential))?;
    let line = Line::new(Mark::Done, name.as_str().into());
    Ok(line.with(Detail::Text(plan::version(name, &system))))
}

/// What the bar of a Mac brought in shows of its system's build: the derivations built of those to build, and the
/// newest line of a build's log.
#[derive(Default)]
struct Shown {
    built: Option<(u64, u64)>,
    line: Option<String>,
}

impl Shown {
    /// Takes `building` in and returns the step it shows, as `3 / 12 · <line>`.
    fn with(&mut self, building: Building) -> String {
        match building {
            Building::Progress(builds) => self.built = Some((builds.done, builds.expected)),
            Building::Line(line) => self.line = Some(crate::follow::stored(&line)),
        }
        let built = (self.built).map(|(done, expected)| format!("{done} / {expected}"));
        let shown: Vec<&str> = [built.as_deref(), self.line.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        shown.join(" · ")
    }
}

/// Runs [`commands`] of `system` in turn, `credential` on the standard input of the last.
///
/// # Errors
///
/// A command failing to run or exiting unsuccessfully.
fn switch(system: &System, credential: &Credential<Host>) -> Result<()> {
    let [set, activate, install] = commands(system);
    run(set, None).with_context(|| format!("failed to set the system profile to `{system}`"))?;
    run(activate, None).with_context(|| format!("failed to activate `{system}`"))?;
    run(install, Some(&credential.to_bytes()))
        .with_context(|| format!("failed to write `{}`", Credential::<Host>::DARWIN_PATH))
}

/// Returns the commands that bring this Mac in on `system`, each through `sudo`:
/// [`System::switch_commands`], then the credential written from standard input at
/// [`Credential::DARWIN_PATH`], in the state directory the activation creates.
#[must_use]
pub fn commands(system: &System) -> [Command; 3] {
    let mut installed = Command::new("sh");
    installed.args([
        "-c",
        "umask 077 && cat >\"$0\"",
        Credential::<Host>::DARWIN_PATH,
    ]);
    let [set, activate] = system.switch_commands();
    [set, activate, installed].map(|command| sudo(&command))
}

/// Returns `command` run as root through `sudo`.
fn sudo(command: &Command) -> Command {
    let mut sudo = Command::new("sudo");
    sudo.arg(command.get_program()).args(command.get_args());
    sudo
}

/// Runs `command` to its end on the terminal, `input` written to its standard input where given.
fn run(mut command: Command, input: Option<&[u8]>) -> Result<()> {
    let ran = format!("{command:?}");
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to run {ran}"))?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin
            .write_all(input)
            .with_context(|| format!("failed to write to {ran}"))?;
    }
    let status = child
        .wait()
        .with_context(|| format!("failed to wait for {ran}"))?;
    if !status.success() {
        bail!("{ran} exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bringing a Mac in switches, then writes the credential from standard input at the path the
    // daemon reads, each through `sudo`.
    #[test]
    fn a_mac_is_brought_in_through_sudo() {
        let toplevel = "/nix/store/00000000000000000000000000000000-darwin-system-26.11";
        let system = nix::test_utils::system(toplevel.parse().expect("a store path"));
        let ran: Vec<String> = commands(&system)
            .iter()
            .map(|command| {
                std::iter::once(command.get_program())
                    .chain(command.get_args())
                    .map(|word| word.to_string_lossy().replace(toplevel, "<system>"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        assert_eq!(
            ran,
            [
                "sudo <system>/sw/bin/nix-env --profile /nix/var/nix/profiles/system --set <system>",
                "sudo <system>/activate",
                "sudo sh -c umask 077 && cat >\"$0\" /Library/Application Support/locket/locket",
            ]
        );
    }
}
