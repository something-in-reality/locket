//! `Locket COMMAND [ARGUMENT...]`: runs COMMAND as a child process, forwards each SIGTERM this
//! process receives to it, and exits with the child's exit status.
//!
//! launchd runs the launcher as the daemons `locket`, which runs `locketd`, and `locket-activate`,
//! which runs the system's activation, so the launcher is the responsible process for every process
//! that locket starts. macOS privacy permissions (TCC), including Full Disk Access, are therefore
//! granted to the launcher and listed under its file name, `Locket`. A permission identifies a
//! program by path and by code requirement, and for an ad-hoc signature the code requirement is the
//! hash of the program's code. The launcher is this single file, built with only rustc from the
//! nixpkgs that locket's flake pins as `launcher-nixpkgs`, so its store path and bytes change only
//! when this file or that nixpkgs changes.

use std::ffi::c_int;
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicI32, Ordering};

/// `SIGTERM`, 15 on macOS and Linux.
const SIGTERM: c_int = 15;

/// The exit status if no command is given, sysexits' `EX_USAGE`.
const USAGE: u8 = 64;

/// The exit status if the command fails to start, sysexits' `EX_OSERR`.
const UNSTARTED: u8 = 71;

/// The child's process id once the child has started. Before that, 0, or [`PENDING`] if a
/// SIGTERM has arrived.
static CHILD: AtomicI32 = AtomicI32::new(0);

/// The value of [`CHILD`] while a SIGTERM is pending until the child starts.
const PENDING: i32 = -1;

#[expect(
    unsafe_code,
    reason = "declares libc's `signal` and `kill`, which std does not provide"
)]
mod c {
    use std::ffi::c_int;

    unsafe extern "C" {
        /// Installs `handler` for `signal`, with BSD semantics on macOS and glibc.
        pub(crate) safe fn signal(signal: c_int, handler: extern "C" fn(c_int)) -> usize;
        /// Sends `signal` to process `pid`.
        pub(crate) safe fn kill(pid: i32, signal: c_int) -> c_int;
    }
}

/// Sends `signal` to the child, or marks it pending until the child starts. It uses only `kill`
/// and atomics, which are safe to call from a signal handler.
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
