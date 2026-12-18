//! [`Programs`]: the programs of a machine, run by stand-ins.
//!
//! `nix` and `nix-store` are run by [`Nix`](crate::Nix) against the machine's store; the programs
//! of a switch are run by the machine's [`Machine`](crate::machine::Machine); `sshd -i` with a
//! configuration echoes its standard input; on a Mac, `hypervisor` is run by its
//! [`Hypervisor`](crate::hypervisor::Hypervisor); and, on the machine
//! the command runs on, `sudo`
//! writes the host's credential, sets the Mac's profile and activates its system. Any other
//! program is not found, and an invocation that a stand-in does not model exits unsuccessfully,
//! as the real program would reject it.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Weak;

use identity::{Credential, Host};
use kernel::{Command, Proc, Process};
use manifest::Class;
use schema::Name;
use schema::kernel::Exit;
use schema::nix::StorePath;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::hosts::Hosts;

/// The hypervisor's command line, on a Mac's `PATH`.
const HYPERVISOR: &str = "hypervisor";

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
pub(crate) struct Programs {
    pub(crate) machine: Name,
    pub(crate) root: PathBuf,
    pub(crate) hosts: Weak<Hosts>,
}

impl Proc for Programs {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        let hosts = self.hosts.upgrade().ok_or(io::ErrorKind::NotFound)?;
        let known = [
            "nix",
            "nix-store",
            "nix-env",
            "readlink",
            "systemctl",
            "systemd-run",
            "systemd-bless-boot",
            "launchctl",
            "sudo",
            "sshd",
            "chmod",
        ];
        let mac = hosts.nix.configured(&self.machine).map(Class::from) == Some(Class::Darwin);
        let hypervisor = command.program == HYPERVISOR && mac;
        if !known.contains(&command.program.as_str()) && !hypervisor {
            return Err(io::ErrorKind::NotFound.into());
        }
        let (machine, root) = (self.machine.clone(), self.root.clone());
        let (stdin, mut input) = tokio::io::duplex(1 << 16);
        let (mut output, stdout) = tokio::io::duplex(1 << 16);
        let (mut error, stderr) = tokio::io::duplex(1 << 16);
        let ran = tokio::spawn(async move {
            let mut read = Vec::new();
            input.read_to_end(&mut read).await?;
            let ran = if command.program == "sshd" {
                sshd_i(&command.arguments, read)
            } else {
                run(&hosts, &machine, &root, &command, read).await
            };
            let (out, err) =
                tokio::join!(output.write_all(&ran.stdout), error.write_all(&ran.stderr));
            out?;
            err?;
            io::Result::Ok(Exit::Exited(ran.status))
        });
        Ok(Process {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            status: Box::pin(async move { ran.await.map_err(io::Error::other)? }),
        })
    }
}

/// Runs `command` with `stdin` on `machine`, whose store's files are under `root`.
async fn run(
    hosts: &Hosts,
    machine: &Name,
    root: &Path,
    command: &Command,
    stdin: Vec<u8>,
) -> Output {
    let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
    match command.program.as_str() {
        "nix" => hosts.nix.nix(machine, &words).await,
        "nix-store" => hosts.nix.nix_store(machine, &words, &stdin),
        "chmod" => chmod(&words),
        HYPERVISOR => {
            let hypervisor = hosts.hypervisor(machine);
            let (output, created) = hypervisor.run(&words, stdin);
            if let Some(guest) = created {
                hosts.joined(&guest, hypervisor.guests()[&guest].image.clone());
            }
            output
        }
        "sudo" => match words.as_slice() {
            ["/bin/sh", "-c", _, file] if *file == Credential::<Host>::DARWIN_PATH => {
                write(&root.join(file.trim_start_matches('/')), &stdin)
            }
            [nix_env, rest @ ..] if nix_env.ends_with("/sw/bin/nix-env") => {
                hosts.machine(machine).run("nix-env", rest, root)
            }
            [activate] if activate.ends_with("/activate") => {
                match activate.trim_end_matches("/activate").parse::<StorePath>() {
                    Ok(system) => {
                        hosts.machine(machine).activated(system);
                        Output::ok(Vec::new())
                    }
                    Err(_) => Output::failed("sudo: not a system's activation", 1),
                }
            }
            _ => Output::failed("sudo: an invocation not modelled", 1),
        },
        program => {
            let machined = hosts.machine(machine);
            let output = machined.run(program, &words, root);
            if machined.rebooting() {
                hosts.rebooted(machine);
            }
            output
        }
    }
}

/// Runs `sshd` with `arguments`. The only modelled invocation is `-i -e -f <config>`, which
/// serves one connection on the standard streams by echoing its input.
fn sshd_i(arguments: &[String], stdin: Vec<u8>) -> Output {
    match arguments {
        [i, e, f, _] if i == "-i" && e == "-e" && f == "-f" => Output::ok(stdin),
        _ => Output::failed("sshd: an invocation not modelled", 255),
    }
}

/// Sets the mode of each path of `words`, `<mode> <path>...`, as `chmod` does: the paths are a
/// kernel's state directory's, so on the machine running the simulation.
fn chmod(words: &[&str]) -> Output {
    use std::os::unix::fs::PermissionsExt as _;
    let [mode, paths @ ..] = words else {
        return Output::failed("chmod: missing operand", 1);
    };
    let Ok(mode) = u32::from_str_radix(mode, 8) else {
        return Output::failed(&format!("chmod: invalid mode: `{mode}`"), 1);
    };
    for path in paths {
        let permissions = std::fs::Permissions::from_mode(mode);
        if let Err(error) = std::fs::set_permissions(path, permissions) {
            return Output::failed(&format!("chmod: {path}: {error}"), 1);
        }
    }
    Output::ok(Vec::new())
}

/// Writes `content` to `file` as root's shell does, creating its directory first.
fn write(file: &Path, content: &[u8]) -> Output {
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(file, content));
    match written {
        Ok(()) => Output::ok(Vec::new()),
        Err(error) => Output::failed(&format!("sh: {}: {error}", file.display()), 1),
    }
}
