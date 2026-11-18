//! [`Shpool`]: one user's shpool, through its command line: the sessions it lists, and a terminal
//! attached to one of them by the session rule.

use std::path::{Path, PathBuf};
use std::time::Duration;

use pty_process::Pty;
use shpool_protocol::{ListReply, SessionStatus};
use tokio::process::Child;
use tokio::time::{Instant, sleep};

use super::user::as_user;
use crate::error::{Error, Result};
use crate::protocol::Size;

/// How often an attach is checked for its session listing as attached.
const POLL: Duration = Duration::from_millis(25);

/// How long an attach that keeps running waits for its session to list as attached.
const CONFIRM: Duration = Duration::from_secs(5);

impl From<Size> for pty_process::Size {
    fn from(size: Size) -> Self {
        pty_process::Size::new(size.rows.get(), size.columns.get())
    }
}

/// A user's shpool: the `shpool` program, run as the user against the daemon listening on
/// `socket`.
#[derive(Debug)]
pub(crate) struct Shpool<'a> {
    user: &'a str,
    socket: PathBuf,
    program: PathBuf,
}

impl<'a> Shpool<'a> {
    /// Returns `user`'s shpool, whose daemon listens on `<sockets>/<user>/shpool.socket`.
    ///
    /// # Errors
    ///
    /// [`Error::Program`] when `shpool` is absent from the server's PATH.
    pub(crate) fn new(sockets: &Path, user: &'a str) -> Result<Shpool<'a>> {
        let program = which::which("shpool").map_err(|source| Error::Program {
            program: "shpool",
            source: source.into(),
        })?;
        Ok(Shpool {
            user,
            socket: sockets.join(user).join("shpool.socket"),
            program,
        })
    }

    /// Returns `shpool --socket <socket> --no-daemonize` as the user: a request reaches the
    /// user's daemon and never starts one of its own.
    fn command(&self) -> Result<tokio::process::Command> {
        let mut command = as_user(self.user, &self.program)?;
        command
            .arg("--socket")
            .arg(&self.socket)
            .arg("--no-daemonize");
        Ok(command)
    }

    /// Returns the user's sessions, from `shpool list --json`.
    ///
    /// # Errors
    ///
    /// [`Error::Shpool`] when the daemon answers no listing, and [`Error::Sessions`] when its
    /// listing fails to parse.
    pub(crate) async fn list(&self) -> Result<Vec<shpool_protocol::Session>> {
        let output = self
            .command()?
            .args(["list", "--json"])
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|source| Error::Spawn {
                program: self.program.clone(),
                source,
            })?;
        if !output.status.success() {
            return Err(Error::Shpool {
                user: self.user.to_owned(),
                socket: self.socket.clone(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        let reply: ListReply = serde_json::from_slice(&output.stdout)
            .map_err(|source| Error::Sessions(source.into()))?;
        Ok(reply.sessions)
    }

    /// Attaches a pseudo-terminal of `size` to a session, and returns the session's name with
    /// `shpool attach` and the terminal's master.
    ///
    /// With `name`, the session is the listed session of that name, taken from any terminal
    /// attached to it. Without, it is the most recently detached, else the next, else a new one
    /// named by the least positive integer no session holds. An attach that ends before its
    /// session lists as attached lost the session to another terminal, and the next is tried.
    /// The caller holds every other attach off until this returns.
    ///
    /// # Errors
    ///
    /// [`Error::Ended`] when no session of `name` is listed, [`Error::Attach`] when every attach
    /// ends first, and the errors of [`Shpool::list`].
    pub(crate) async fn attach(
        &self,
        size: Size,
        term: &str,
        name: Option<&str>,
    ) -> Result<(String, Child, Pty)> {
        let sessions = self.list().await?;
        if let Some(name) = name {
            if sessions.iter().all(|session| session.name != name) {
                return Err(Error::Ended {
                    session: name.to_owned(),
                });
            }
            return match self.try_attach(name, size, term, true).await? {
                Some((child, pty)) => Ok((name.to_owned(), child, pty)),
                None => Err(Error::Attach {
                    user: self.user.to_owned(),
                }),
            };
        }
        let mut detached: Vec<_> = sessions
            .iter()
            .filter(|session| matches!(session.status, SessionStatus::Disconnected))
            .collect();
        detached.sort_by_key(|session| std::cmp::Reverse(session.last_disconnected_at_unix_ms));
        let unused = (1u32..)
            .map(|number| number.to_string())
            .find(|name| sessions.iter().all(|session| &session.name != name))
            .expect("the integers outnumber the sessions");
        let names = detached
            .into_iter()
            .map(|session| session.name.clone())
            .chain([unused]);
        for name in names {
            if let Some((child, pty)) = self.try_attach(&name, size, term, false).await? {
                return Ok((name, child, pty));
            }
        }
        Err(Error::Attach {
            user: self.user.to_owned(),
        })
    }

    /// Runs `shpool attach <name>` in a new pseudo-terminal, with `--force` when `force` takes
    /// the session from a terminal attached to it, and returns it once the session lists as
    /// attached, or once [`CONFIRM`] passes with the attach running; `None` when the attach ends
    /// first.
    async fn try_attach(
        &self,
        name: &str,
        size: Size,
        term: &str,
        force: bool,
    ) -> Result<Option<(Child, Pty)>> {
        let (pty, pts) = pty_process::open()?;
        pty.resize(size.into())?;
        let mut attach = self.command()?;
        attach.arg("attach");
        if force {
            attach.arg("--force");
        }
        attach.arg(name);
        let mut child = pty_process::Command::from(attach)
            .env("TERM", term)
            .spawn(pts)?;
        let deadline = Instant::now() + CONFIRM;
        while Instant::now() < deadline {
            tokio::select! {
                _ = child.wait() => return Ok(None),
                () = sleep(POLL) => {}
            }
            let attached = self.list().await?.into_iter().any(|session| {
                session.name == name && matches!(session.status, SessionStatus::Attached)
            });
            if attached {
                break;
            }
        }
        Ok(Some((child, pty)))
    }
}
