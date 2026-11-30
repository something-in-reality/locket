//! Commands as another unix user: the platform's [`SWITCH`] when the server runs as root, else the
//! server's own user alone.
//!
//! [`as_user`] is the one place the server switches user. Its root branch, which the switch serves
//! with the user's uid, gid and supplementary groups, runs in the virtual-machine test; the
//! integration tests run the server as an ordinary user, through the other branch.

use std::path::Path;

use tokio::process::Command;
use uzers::os::unix::UserExt as _;

use super::platform::{self, SWITCH};
use crate::error::{Error, Result};

/// The POSIX shell that loads a login environment.
const SH: &str = "/bin/sh";

/// The variables the switch sets from the user's passwd entry.
const PASSWD_VARIABLES: [&str; 3] = ["HOME", "USER", "LOGNAME"];

/// Returns a command that runs `program`, an absolute path, as `user` in an environment holding
/// only the user's `HOME`, `USER` and `LOGNAME`.
///
/// As root, the command is [`SWITCH`] with [`platform::switch`]'s arguments, then `program`. As
/// another user, it is `program` itself, only for the server's own user, the passwd entry of its
/// effective user id, with those variables from that entry, as the switch sets them.
///
/// # Errors
///
/// [`Error::Program`] when [`SWITCH`] is absent from the server's PATH, and [`Error::Switch`] when
/// the server runs as another user than root and `user`.
pub(crate) fn as_user(user: &str, program: &Path) -> Result<Command> {
    if rustix::process::geteuid().is_root() {
        let switch = which::which(SWITCH).map_err(|source| Error::Program {
            program: SWITCH,
            source: source.into(),
        })?;
        #[expect(
            clippy::disallowed_methods,
            reason = "exec runs a request's program as its user through the platform's switch"
        )]
        let mut command = Command::new(switch);
        command
            .env_clear()
            .args(platform::switch(user))
            .arg(program);
        return Ok(command);
    }
    let entry = uzers::get_user_by_uid(rustix::process::geteuid().as_raw());
    let own = entry
        .as_ref()
        .map(|entry| entry.name().to_string_lossy().into_owned())
        .unwrap_or_default();
    let Some(entry) = entry.filter(|_| user == own) else {
        return Err(Error::Switch {
            user: user.to_owned(),
            own,
        });
    };
    let [home, name, logname] = PASSWD_VARIABLES;
    #[expect(
        clippy::disallowed_methods,
        reason = "exec runs a request's program as its own user"
    )]
    let mut command = Command::new(program);
    command
        .env_clear()
        .env(home, entry.home_dir())
        .env(name, &own)
        .env(logname, &own);
    Ok(command)
}

/// Returns a command that runs `argv` as `user` in the user's login environment: a login `sh`
/// reads the system's profile and the user's, changes to the user's home, then executes `argv` as
/// given, unparsed. An empty `argv` exits 0.
///
/// # Errors
///
/// As [`as_user`].
pub(crate) fn login(user: &str, argv: &[String]) -> Result<Command> {
    let mut command = as_user(user, Path::new(SH))?;
    command
        .args(["-l", "-c", r#"cd 2>/dev/null; exec "$@""#, "sh"])
        .args(argv);
    Ok(command)
}
