//! belmont-nixos: a NixOS host's one belmont process.
//!
//! `belmont-nixos serve --config <input>` binds the host's one endpoint and serves its protocols on
//! one router: admission, whose `protocol::admission::Admission` is also the endpoint's hook;
//! exec; and the log and the blob store on the hosts whose roles name them. It runs its tasks in
//! one set: converge on every host, the keep loop beside a blob store, and the builder on a
//! builder. Each task decides from the log's folds through `protocol`'s pure decisions. The
//! process runs until systemd stops it or a task fails, when it exits and systemd restarts it.
//!
//! The hidden subcommands are `switch`, the transient unit converge starts, and `evaluate`, the
//! evaluating half of `build`'s contract.
//!
//! The process runs on Linux, as a NixOS host does; built for another platform, the binary
//! reports where it runs and exits.

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    linux::main()
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("belmont-nixos runs on Linux, as a NixOS host's process");
    std::process::ExitCode::FAILURE
}
