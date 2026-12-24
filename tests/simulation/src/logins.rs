//! The logins of a machine: the programs with which [`Unsafe`](unsafe_::Unsafe) opens a session, run by
//! stand-ins.
//!
//! On a terminal, a user's shell first writes `<user>@<host> <columns>x<rows>$ `, writes each size the
//! terminal takes from then on in the same way, and echoes each key. `exit <status>` ends it. A user's
//! shell runs the programs `whoami`, `cat` and `exit <status>`. On NixOS, the unit of a program that
//! exits unsuccessfully fails.

use std::io;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use schema::Name;
use schema::kernel::Exit;
use schema::programs::{Command, Input, Size};
use tokio::io::{AsyncWriteExt as _, copy};
use tokio::sync::{mpsc, oneshot};
use unsafe_::{Process, Screen, Shown, System};

use crate::hosts::Hosts;

/// A login that a command opens: whose, and the program that their shell runs, or an empty one for
/// the shell itself.
#[derive(Debug)]
pub(crate) struct Login {
    unit: Option<String>,
    user: String,
    program: String,
    /// Whether it is on the terminal it is given.
    on_terminal: bool,
}

impl Login {
    pub(crate) fn of(command: &Command, system: System) -> Option<Login> {
        let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
        match (system, command.program.as_str(), words.as_slice()) {
            (System::Nixos, "systemd-run", words) => {
                Login::service(words).filter(|login| !login.on_terminal)
            }
            (System::Nixos, "/bin/sh", ["-c", script, "sh", words @ ..])
                if script.starts_with("exec systemd-run \"-pTTYPath=$(tty)\"") =>
            {
                Login::service(words).filter(|login| login.on_terminal)
            }
            (System::Darwin, "/usr/bin/login", ["-fpq", user]) => Some(Login {
                unit: None,
                user: (*user).to_owned(),
                program: String::new(),
                on_terminal: !command.environment.is_empty(),
            }),
            (System::Darwin, "/usr/bin/su", ["-l", user, "-c", program]) => Some(Login {
                unit: None,
                user: (*user).to_owned(),
                program: (*program).to_owned(),
                on_terminal: !command.environment.is_empty(),
            }),
            _ => None,
        }
    }

    fn service(words: &[&str]) -> Option<Login> {
        let end = words.iter().position(|word| *word == "--")?;
        let (options, program) = (&words[..end], &words[end + 1..]);
        let option = |name: &str| options.iter().find_map(|word| word.strip_prefix(name));
        let (unit, user) = (option("--unit=")?, option("--uid=")?);
        let program = match program {
            ["/bin/sh", "-c", _] => "",
            ["/bin/sh", "-c", _, "sh", program] => program,
            _ => return None,
        };
        let expanded = !options.contains(&"--expand-environment=no");
        if expanded || !options.contains(&"-pPAMName=login") {
            return None;
        }
        Some(Login {
            unit: Some(format!("{unit}.service")),
            user: user.to_owned(),
            program: program.to_owned(),
            on_terminal: !options.contains(&"--pipe"),
        })
    }

    pub(crate) fn spawn(self, hosts: &Hosts, machine: &Name) -> Process {
        let (stdin, mut input) = tokio::io::duplex(1 << 16);
        let (mut output, stdout) = tokio::io::duplex(1 << 16);
        let (mut error, stderr) = tokio::io::duplex(1 << 16);
        let (exited, ran) = oneshot::channel();
        let machine = hosts.machine(machine);
        let open = hosts.log_in();
        hosts.tasks().spawn(async move {
            let _open = open;
            let status = match self.program.split_once(' ') {
                None if self.program == "whoami" => {
                    let user = format!("{}\n", self.user);
                    output.write_all(user.as_bytes()).await.map(|()| 0)
                }
                None if self.program == "cat" => copy(&mut input, &mut output).await.map(|_| 0),
                Some(("cat;", after)) => {
                    let written = after.strip_prefix("echo ").expect("an echo").to_owned() + "\n";
                    let copied = copy(&mut input, &mut output).await;
                    copied
                        .and(output.write_all(written.as_bytes()).await)
                        .map(|()| 0)
                }
                Some(("exit", status)) => Ok(status.parse().expect("a status")),
                _ => {
                    let unknown = format!("{}: not found\n", self.program);
                    error.write_all(unknown.as_bytes()).await.map(|()| 127)
                }
            };
            if let (Some(unit), Ok(1..)) = (&self.unit, &status) {
                machine.fail_unit(unit, "exit-code", "");
            }
            drop((output, error));
            drop(exited.send(status.map(Exit::Exited)));
            Ok(())
        });
        Process {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            status: Box::pin(async move { ran.await.map_err(io::Error::other)? }),
        }
    }

    pub(crate) fn show(self, hosts: &Hosts, machine: &Name, screen: Screen) -> Shown {
        let (shown, output) = mpsc::unbounded_channel();
        let (exited, ran) = oneshot::channel();
        let prompt = format!("{}@{machine}", self.user);
        let open = hosts.log_in();
        hosts.tasks().spawn(async move {
            let _open = open;
            let Screen { size, mut input } = screen;
            let sized =
                |Size { columns, rows }| Bytes::from(format!("{prompt} {columns}x{rows}$ "));
            let mut next = Some(sized(size));
            while let Some(written) = next {
                if shown.send(Ok(written)).is_err() {
                    break;
                }
                next = tokio::select! {
                    Some(Ok(input)) = input.next() => match input {
                        Input::Resize(size) => Some(sized(size)),
                        Input::Bytes(typed) => {
                            let status = std::str::from_utf8(&typed).ok();
                            let status = status.and_then(|line| line.strip_prefix("exit "));
                            let status = status.and_then(|status| status.trim().parse().ok());
                            if let Some(status) = status {
                                exited.send(Exit::Exited(status)).ok();
                                return Ok(());
                            }
                            Some(typed.into())
                        }
                    },
                    () = shown.closed() => None,
                };
            }
            // SIGHUP.
            exited.send(Exit::Signaled(1)).ok();
            Ok(())
        });
        let output = stream::unfold(output, |mut output| async move {
            Some((output.recv().await?, output))
        });
        Shown {
            output: output.boxed(),
            status: Box::pin(async move { ran.await.map_err(io::Error::other) }),
        }
    }
}
