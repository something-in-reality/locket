//! [`Programs`]: the programs of a machine, run by stand-ins.
//!
//! `nix` and `nix-store` are run by [`Nix`](crate::Nix) against the machine's store, and a copy from
//! another store, with the shell that joins it to its call, by [`serve`](crate::serve); the programs
//! of a switch are run by the machine's [`Machine`](crate::machine::Machine); and `sshd -i` with
//! a configuration echoes its standard input. A Mac's activation creates its guests, as its
//! hypervisor's module does ([`Hosts::create_guests`]). Any other program is not found, and an invocation
//! that a stand-in does not model exits unsuccessfully, as the real program would reject it.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use kernel::{Command, Proc, Process};
use schema::Name;
use schema::kernel::Exit;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::oneshot;

use crate::hosts::Hosts;
use crate::machine::Op;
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
            "sshd",
            "chmod",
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
                    ("nix-store", ["--serve"]) => {
                        serve::serve(nix, &machine, input, &mut output).await?
                    }
                    (program, words) => {
                        let mut read = Vec::new();
                        input.read_to_end(&mut read).await?;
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
}

/// Runs `program` with `words` on `machine`, whose store's files are under `root`, once it has read
/// `stdin`.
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
        "sshd" => sshd_i(words, stdin),
        "chmod" => chmod(words),
        program => {
            let machined = hosts.machine(machine);
            let activations = |ops: Vec<Op>| {
                let activated = ops.iter().filter(|op| matches!(op, Op::Activated(_)));
                activated.count()
            };
            let before = activations(machined.ops());
            let output = machined.run(program, words, root)?;
            if machined.rebooting()? {
                hosts.rebooted(machine);
            }
            if activations(machined.ops()) > before {
                hosts.create_guests(machine, root);
            }
            output
        }
    })
}

/// Runs `sshd` with `arguments`. The only modelled invocation is `-i -e -f <config>`, which
/// serves one connection on the standard streams by echoing its input.
fn sshd_i(words: &[&str], stdin: Vec<u8>) -> Output {
    match words {
        ["-i", "-e", "-f", _] => Output::ok(stdin),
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
