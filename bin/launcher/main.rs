//! `Locket COMMAND [ARGUMENT...]`: runs COMMAND as a child, sends it each SIGTERM this process
//! receives, and exits as it exits.
//!
//! launchd runs the launcher as the daemon `locket`, so the launcher is the responsible process
//! of everything locket's process starts, and macOS's privacy permissions (TCC), Full Disk Access
//! among them, are granted to it, listed by its file's name, `Locket`. A permission names its
//! program by path and by code requirement, which for an ad-hoc signature is the hash of the
//! program's code: the launcher is this one file, built with rustc alone by the nixpkgs locket's
//! flake pins as `launcher-nixpkgs`, so its store path and bytes change only with this file and
//! that nixpkgs.

use std::ffi::c_int;
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicI32, Ordering};

/// `SIGTERM`, 15 on macOS and Linux.
const SIGTERM: c_int = 15;

/// The exit status of a call without a command, sysexits' `EX_USAGE`.
const USAGE: u8 = 64;

/// The exit status of a command that does not start, sysexits' `EX_OSERR`.
const UNSTARTED: u8 = 71;

/// Before the child starts, 0, or [`PENDING`] once a SIGTERM has come; then the child's id.
static CHILD: AtomicI32 = AtomicI32::new(0);

/// [`CHILD`] while a SIGTERM waits for the child to start.
const PENDING: i32 = -1;

#[allow(unsafe_code)]
mod c {
    use std::ffi::c_int;

    unsafe extern "C" {
        /// Installs `handler` for `signal`, with BSD semantics on macOS and glibc.
        pub(crate) safe fn signal(signal: c_int, handler: extern "C" fn(c_int)) -> usize;
        /// Sends `signal` to process `pid`.
        pub(crate) safe fn kill(pid: i32, signal: c_int) -> c_int;
    }
}

/// Sends `signal` to the child, or marks it pending until the child starts. It calls only
/// `kill` and atomics, which a signal handler may.
extern "C" fn forward(signal: c_int) {
    if let Err(child) = CHILD.compare_exchange(0, PENDING, Ordering::SeqCst, Ordering::SeqCst)
        && child > 0
    {
        c::kill(child, signal);
    }
}

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let Some(program) = arguments.next() else {
        return ExitCode::from(USAGE);
    };
    c::signal(SIGTERM, forward);
    let Ok(mut child) = Command::new(program).args(arguments).spawn() else {
        return ExitCode::from(UNSTARTED);
    };
    let id = i32::try_from(child.id()).expect("a process id is an i32");
    if CHILD.swap(id, Ordering::SeqCst) == PENDING {
        c::kill(id, SIGTERM);
    }
    let Ok(status) = child.wait() else {
        return ExitCode::from(UNSTARTED);
    };
    let code = status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1);
    ExitCode::from(u8::try_from(code).unwrap_or(u8::MAX))
}
