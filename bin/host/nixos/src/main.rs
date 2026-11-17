//! belmont-nixos: a NixOS host's one belmont process.
//!
//! One endpoint, one router and one task set. Each part gives `main` an iroh `ProtocolHandler`, a
//! future, or both, and decides from the log's folds through `protocol`'s pure functions. The
//! process starts its parts in this order:
//!
//! 1. Start: journal logging at `info`, the host input from `--config`, the credential systemd
//!    hands it, and `$STATE_DIRECTORY`.
//! 2. Admission: the endpoint, bound under the host's key with n0's preset and mDNS, admitting
//!    what the newest `Declaration` names, and the bootstrap's before one is read.
//! 3. The log, on the log's host: its server on the router, its access table following the newest
//!    `Declaration`. Every other host reaches the log at the bootstrap's log host.
//! 4. The blob store, on a builder, an object host, the provisioner, and every host that carries a
//!    user: on the router, its collector protecting what the homes hold.
//! 5. Exec: its server on the router, answering the operator's endpoints.
//! 6. The homes: each user's document on the router, synced with the cluster's other hosts.
//! 7. The component host: on the router, serving the components in `--apps`, and forwarding a
//!    request for any other app to a host that runs it.
//! 8. Secrets: each sealed copy the input places, opened into `/run/belmont/secrets`.
//! 9. Confirmation: the router serves, and systemd is told the process is ready.
//! 10. The folds every host holds: the newest `Declaration`, the `Deploy`s and the `Status`es; the
//!     homes; and the HTTP listener on loopback, which routes `<app>.localhost` to its app.
//! 11. Converge: the system the newest `Deploy` names, installed and switched to, and the `Status`
//!     the log is missing.
//! 12. The keep loop, beside the blob store of a host that holds closures.
//! 13. The builder, on a builder.
//! 14. The provisioner and its tunnel's connector, on the provisioner's host.
//!
//! The process runs until systemd stops it or a part fails, when it exits and systemd restarts
//! it. The hidden subcommands are `switch`, the transient unit converge starts, and `evaluate`,
//! the evaluating half of `build`'s contract.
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
