//! What exec binds to on the host's platform: the program root runs another user's program
//! through, and the service manager's command that starts a user's shpool daemon.
//!
//! On Linux, util-linux's `runuser --user` and the `shpool@<user>.socket` systemd unit. On macOS,
//! `sudo --user` and the `org.nixos.shpool-<user>` launchd daemon. Each switch sets the user's
//! uid, gid and supplementary groups, and `HOME`, `USER` and `LOGNAME` from the user's passwd
//! entry, and returns the program's exit status as its own.

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("exec's server runs on Linux and macOS");

/// The program root runs another user's program through.
#[cfg(target_os = "linux")]
pub(crate) const SWITCH: &str = "runuser";

/// The program root runs another user's program through.
#[cfg(target_os = "macos")]
pub(crate) const SWITCH: &str = "sudo";

/// Returns the arguments of [`SWITCH`] between its name and the program it runs as `user`.
#[cfg(target_os = "linux")]
pub(crate) fn switch(user: &str) -> [&str; 3] {
    ["--user", user, "--"]
}

/// Returns the arguments of [`SWITCH`] between its name and the program it runs as `user`:
/// without a prompt, with `HOME` the user's.
#[cfg(target_os = "macos")]
pub(crate) fn switch(user: &str) -> [&str; 5] {
    ["--non-interactive", "--set-home", "--user", user, "--"]
}

/// Returns the command that starts `user`'s shpool daemon.
#[cfg(target_os = "linux")]
pub(crate) fn start(user: &str) -> String {
    format!("systemctl start shpool@{user}.socket")
}

/// Returns the command that starts `user`'s shpool daemon.
#[cfg(target_os = "macos")]
pub(crate) fn start(user: &str) -> String {
    format!("launchctl kickstart system/org.nixos.shpool-{user}")
}
