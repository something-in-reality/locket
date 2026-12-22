//! The socket through which the programs of a host reach its kernel ([`net::local`]).
//!
//! Every user of the host may connect to it. The operating system says which user a program runs
//! as, so the user needs no key, and the declaration what the user may call.

use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use kernel::Kernel;
use nix::unistd::{Uid, User};
use schema::{Report, UserName};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;

/// How long the socket waits before it accepts again once it failed to, as where the process has as
/// many files open as it may.
const WAIT: Duration = Duration::from_secs(1);

/// The user of a program that connects has no name that a declaration gives a user.
#[derive(Debug, thiserror::Error)]
enum Nameless {
    /// The operating system does not say who the user is.
    #[error("failed to read the user of a program")]
    Unread(#[source] io::Error),
    /// No user has the id.
    #[error("no user has the id {0}")]
    Unknown(u32),
    /// The user's name is not one that a declaration has.
    #[error("invalid name of the user {0}")]
    Invalid(u32, #[source] schema::ParseError),
}

/// Opens the socket at `path` for every user of the host, in the place of one that an earlier
/// process left.
///
/// # Errors
///
/// Returns an error if the earlier socket cannot be removed, or this one not bound.
pub(crate) fn open(path: &Path) -> io::Result<UnixListener> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, Permissions::from_mode(0o666))?;
    Ok(listener)
}

/// Answers the call of each program that connects to `listener`, as its user, through `kernel`.
pub(crate) async fn serve(listener: UnixListener, kernel: &Kernel) {
    let mut answering = JoinSet::new();
    loop {
        while answering.try_join_next().is_some() {}
        let connection = match listener.accept().await {
            Ok((connection, _)) => connection,
            Err(error) => {
                tracing::warn!("failed to accept a program: {}", Report::new(&error));
                tokio::time::sleep(WAIT).await;
                continue;
            }
        };
        let kernel = kernel.clone();
        answering.spawn(async move {
            match user(&connection).await {
                Ok(user) => {
                    if let Err(error) = kernel.answer(user.clone(), connection).await {
                        tracing::info!("no call of `{user}`: {}", Report::new(&error));
                    }
                }
                Err(nameless) => tracing::warn!("{}", Report::new(&nameless)),
            }
        });
    }
}

/// Returns the user that the program at the other end of `connection` ran as when it connected.
///
/// # Errors
///
/// Returns [`Nameless`] where the user has no name that a declaration gives a user.
async fn user(connection: &UnixStream) -> Result<UserName, Nameless> {
    let id = connection.peer_cred().map_err(Nameless::Unread)?.uid();
    // The host's directory of users may be a service, which is asked and waited for.
    let found = tokio::task::spawn_blocking(move || User::from_uid(Uid::from_raw(id))).await;
    let found = found.map_err(|error| Nameless::Unread(error.into()))?;
    let found = found.map_err(|error| Nameless::Unread(error.into()))?;
    let user = found.ok_or(Nameless::Unknown(id))?;
    (user.name.parse()).map_err(|error| Nameless::Invalid(id, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_socket_is_every_users_and_says_which_one_a_program_runs_as() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("locket.sock");
        drop(open(&path).expect("the socket of an earlier process"));
        let listener = open(&path).expect("the socket");
        let mode = std::fs::metadata(&path).expect("the socket").permissions();
        assert_eq!(mode.mode() & 0o777, 0o666);
        let (connected, accepted) = tokio::join!(UnixStream::connect(&path), listener.accept());
        let _program = connected.expect("connected");
        let (connection, _) = accepted.expect("accepted");
        let id = std::process::Command::new("id").arg("-un").output();
        let expected = String::from_utf8(id.expect("`id` runs").stdout).expect("a name");
        let user = user(&connection).await.expect("the user");
        assert_eq!(user.as_str(), expected.trim());
    }
}
