//! Commands as another unix user: `runuser --user` when the server runs as root, else the server's
//! own user alone.
//!
//! [`as_user`] is the one place the server switches user. Its root branch, which `runuser` serves
//! with the user's uid, gid and supplementary groups, runs in the virtual-machine test; the
//! integration tests run the server as an ordinary user, through the other branch.

use std::path::Path;

use tokio::process::Command;

use crate::error::{Error, Result};

/// The POSIX shell that loads a login environment.
const SH: &str = "/bin/sh";

/// The variables `runuser --user` sets from the user's passwd entry.
const PASSWD_VARIABLES: [&str; 3] = ["HOME", "USER", "LOGNAME"];

/// Returns a command that runs `program`, an absolute path, as `user` in an environment holding
/// only the user's `HOME`, `USER` and `LOGNAME`.
///
/// As root, the command is `runuser --user <user> -- <program>`. As another user, it is `program`
/// itself, with those variables from the server's own environment, and only for the server's own
/// user.
///
/// # Errors
///
/// [`Error::Program`] when `runuser` is absent from the server's PATH, and [`Error::Switch`] when
/// the server runs as another user than root and `user`.
pub(crate) fn as_user(user: &str, program: &Path) -> Result<Command> {
    if rustix::process::geteuid().is_root() {
        let runuser = which::which("runuser").map_err(|source| Error::Program {
            program: "runuser",
            source: source.into(),
        })?;
        let mut command = Command::new(runuser);
        command
            .env_clear()
            .args(["--user", user, "--"])
            .arg(program);
        return Ok(command);
    }
    let own = std::env::var("USER").unwrap_or_default();
    if user != own {
        return Err(Error::Switch {
            user: user.to_owned(),
            own,
        });
    }
    let mut command = Command::new(program);
    command.env_clear().envs(
        PASSWD_VARIABLES
            .iter()
            .filter_map(|name| Some((name, std::env::var_os(name)?))),
    );
    Ok(command)
}

/// Returns a command that runs `argv` as `user` in the user's login environment: a login `sh`
/// reads the system's profile and the user's, then executes `argv` as given, unparsed. An empty
/// `argv` exits 0.
///
/// # Errors
///
/// As [`as_user`].
pub(crate) fn login(user: &str, argv: &[String]) -> Result<Command> {
    let mut command = as_user(user, Path::new(SH))?;
    command.args(["-l", "-c", r#"exec "$@""#, "sh"]).args(argv);
    Ok(command)
}
