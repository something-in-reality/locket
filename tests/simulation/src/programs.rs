//! [`Programs`]: the programs of a machine, run by stand-ins.
//!
//! `nix` and `nix-store` are run by [`Nix`](crate::Nix) against the machine's store, and a copy from
//! another store, with the shell that joins it to its call, by [`serve`](crate::serve); and the
//! programs of a switch by the machine's [`Machine`](crate::machine::Machine). `hypervisor` and
//! the programs that act on its guests' files are the machine's [`Hypervisor`](crate::Hypervisor). A
//! login is a [`Login`], the one program that runs on a terminal. Any other program is not found, and
//! an invocation that a stand-in does not model exits unsuccessfully, as the real program would
//! reject it.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use schema::Name;
use schema::kernel::Exit;
use schema::programs::Command;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::oneshot;
use unsafe_::{Proc, Process, Screen, Shown};

use crate::hosts::Hosts;
use crate::logins::Login;
use crate::serve;

/// The output of a program and its exit status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Output {
    /// The program's standard output.
    pub(crate) stdout: Vec<u8>,
    /// The program's standard error.
    pub(crate) stderr: Vec<u8>,
    /// The program's exit status.
    pub(crate) status: u8,
}

impl Output {
    /// Returns an output of `stdout` with status 0.
    pub(crate) fn ok(stdout: impl Into<Vec<u8>>) -> Output {
        Output {
            stdout: stdout.into(),
            ..Output::default()
        }
    }

    /// Returns an output of `stderr` with `status`.
    pub(crate) fn failed(stderr: &str, status: u8) -> Output {
        Output {
            stderr: stderr.into(),
            status,
            ..Output::default()
        }
    }
}

/// The programs of `machine`, which is either a host or the machine the command runs on; the
/// latter is the Mac of that name if the locket declares one. The files of the machine's store
/// are under `root`.
pub struct Programs {
    pub(crate) machine: Name,
    pub(crate) root: PathBuf,
    pub(crate) hosts: Weak<Hosts>,
}

impl std::fmt::Debug for Programs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Programs")
            .field("machine", &self.machine)
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl Proc for Programs {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        let hosts = self.hosts.upgrade().ok_or(io::ErrorKind::NotFound)?;
        if let Some(login) = Login::of(&command, hosts.system(&self.machine)) {
            return Ok(login.spawn(&hosts, &self.machine));
        }
        let known = [
            "/bin/sh",
            "nix",
            "nix-store",
            "nix-env",
            "readlink",
            "systemctl",
            "systemd-run",
            "systemd-bless-boot",
            "journalctl",
            "launchctl",
            "hypervisor",
            "stat",
            "chown",
            "rm",
            "test",
        ];
        if !known.contains(&command.program.as_str()) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let (machine, root) = (self.machine.clone(), self.root.clone());
        let (stdin, mut input) = tokio::io::duplex(1 << 16);
        let (mut output, stdout) = tokio::io::duplex(1 << 16);
        let (mut error, stderr) = tokio::io::duplex(1 << 16);
        let (exited, ran) = oneshot::channel();
        let owner = Arc::clone(&hosts);
        owner.tasks().spawn(async move {
            let running = async {
                let nix = hosts.nix();
                let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
                let ran = match (command.program.as_str(), &words[..]) {
                    ("/bin/sh", words) => {
                        serve::copy(nix, &machine, words, input, &mut output).await?
                    }
                    ("nix-store", [.., "--serve"]) => {
                        serve::serve(nix, &machine, input, &mut output).await?
                    }
                    (program, words) => {
                        // Only a program that is told to reads its input, which may never end.
                        let mut read = Vec::new();
                        if words.contains(&"/dev/stdin") || words.contains(&"-") {
                            input.read_to_end(&mut read).await?;
                        }
                        run(&hosts, (&machine, &root), (program, words), read).await?
                    }
                };
                let (out, err) =
                    tokio::join!(output.write_all(&ran.stdout), error.write_all(&ran.stderr));
                out?;
                err?;
                io::Result::Ok(Exit::Exited(ran.status))
            };
            drop(exited.send(running.await));
            Ok(())
        });
        Ok(Process {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            status: Box::pin(async move {
                ran.await
                    .map_err(|_| io::Error::other("the program's stand-in ended without an exit"))?
            }),
        })
    }

    fn show(&self, command: Command, screen: Screen) -> io::Result<Shown> {
        let hosts = self.hosts.upgrade().ok_or(io::ErrorKind::NotFound)?;
        let login = Login::of(&command, hosts.system(&self.machine));
        let login = login.ok_or(io::ErrorKind::NotFound)?;
        Ok(login.show(&hosts, &self.machine, screen))
    }
}

/// Runs `program` with `words` on `machine`, whose store's files are under `root`, with `stdin` as its
/// input. An invocation that is not modelled fails at once and names its arguments.
///
/// # Errors
///
/// Returns the error of a file of the simulation that is not read or written.
async fn run(
    hosts: &Hosts,
    (machine, root): (&Name, &Path),
    (program, words): (&str, &[&str]),
    stdin: Vec<u8>,
) -> io::Result<Output> {
    Ok(match program {
        "nix" => hosts.nix().nix(machine, words, &stdin).await?,
        "nix-store" => hosts.nix().nix_store(machine, words),
        "hypervisor" | "stat" | "chown" | "rm" | "test" => {
            let before = schema::declaration::format(&hosts.release(machine)) == 1;
            let hypervisor = hosts.hypervisor(machine);
            let ran = hypervisor.run(hosts, (program, words), &stdin, before);
            ran.await?
        }
        program => {
            let machined = hosts.machine(machine);
            let output = machined.run(program, words, root)?;
            if machined.rebooting()? {
                hosts.rebooted(machine);
            }
            output
        }
    })
}
