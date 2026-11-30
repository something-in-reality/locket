//! belmont-host: a host's one belmont process.
//!
//! `belmont-host serve`, on Linux, binds the host's one endpoint and serves its protocols on
//! one router: admission, whose `protocol::admission::Admission` is also the endpoint's hook;
//! exec; and the log and the blob store on the hosts whose roles name them. It runs its tasks in
//! one set: the journal's forwarder and converge on every host, the task that keeps the blob
//! store's tags beside a blob store, and the builder on a builder. Each task decides from the
//! log's folds through `protocol`'s pure decisions. The process runs until systemd stops it or a
//! task fails, when it exits and systemd restarts it.
//!
//! The hidden subcommand is `switch`, the process converge starts to switch the host's system,
//! on Linux and on macOS.
//!
//! The platform is a module selected by `cfg`, as `std`'s `sys` is: `linux` under systemd and
//! `darwin` under launchd, each imported as `platform`, each giving the modules both platforms
//! share the same items. Built for another platform, the binary reports where it runs and exits.

#[cfg(target_os = "macos")]
#[expect(
    dead_code,
    reason = "`serve` reads the credential and the secrets' directory, and macOS runs no `serve` yet"
)]
mod darwin;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg_attr(
    target_os = "macos",
    expect(
        dead_code,
        reason = "`serve` opens the secrets, and macOS runs no `serve` yet"
    )
)]
mod secrets;

#[cfg(target_os = "macos")]
use darwin as platform;
#[cfg(target_os = "linux")]
use linux as platform;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> anyhow::Result<()> {
    platform::main()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() -> std::process::ExitCode {
    eprintln!("belmont-host runs on Linux and macOS, as a host's process");
    std::process::ExitCode::FAILURE
}
