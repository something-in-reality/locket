//! What a host's units spell: the agreement between the nix that renders a
//! host (`bin/host/nixos/nix`, `crates/log/nix`) and the programs those units
//! start: the loopback sockets one program binds and another dials, the name
//! systemd hands the boot credential under ([`Credential::NAME`]), the
//! environment the broker's account travels in, the document a generation
//! carries its sealed placements in ([`crate::Sealed`]), and the watchdog
//! bound the daemon reports inside.
//! [`Machine::declared`] is the one declaration, `protocol/machine.json` is
//! what it renders, and each module reads that document.

use identity::Credential;
use serde::Serialize;

/// The names, addresses and bounds a host's units spell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Machine {
    /// The environment variable the broker's password is passed in.
    #[serde(rename = "broker-credential")]
    pub broker_credential: &'static str,
    /// The environment variable the broker's user is passed in.
    ///
    /// The log host's credential unit generates the pair afresh at every boot
    /// and writes it to a root-owned tmpfs environment file; the broker starts
    /// under it and the daemon beside it reads it back
    /// (`belmont_log::Account::from_env`). The names are the broker's own.
    #[serde(rename = "broker-user")]
    pub broker_user: &'static str,
    /// Where a host's binary cache binds (`object::cache::ADDR`).
    ///
    /// The substituter this host's nix reads cluster closures through, over
    /// loopback HTTP, so a closure crosses the mesh as blobs and never as
    /// HTTP.
    pub cache: &'static str,
    /// The name systemd hands the boot credential under.
    pub credential: &'static str,
    /// Where the broker binds on a log host.
    ///
    /// The address the daemon bridging it dials (`belmont_log::LOCAL`) and the
    /// broker's own unit renders as `IGGY_TCP_ADDRESS`.
    pub log: &'static str,
    /// The daemon's QUIC socket (`belmont-nixos`' `PORT`), fixed so the
    /// firewall can name it.
    #[serde(rename = "mesh-port")]
    pub mesh_port: u16,
    /// Where a generation carries its sealed placements, relative to its
    /// toplevel.
    ///
    /// The composition writes it into the closure and the daemon reads it out
    /// of the generation the host is running, so a rotation reaches a host as
    /// an ordinary deploy and nothing asks the log for a secret. The daemon's
    /// unit names the document as a restart trigger, so a generation whose
    /// sealed placements moved reopens them and one whose did not does
    /// nothing. Every closure belmont composes carries the document; a generic
    /// system's is empty.
    pub sealed: &'static str,
    /// The daemon unit's `WatchdogSec=`, in seconds.
    ///
    /// How long the daemon may go without reporting itself alive before
    /// systemd restarts it. The converge loop reports on every step it takes,
    /// so this outlasts that loop's pace with room for a round the log did not
    /// answer; `belmont-nixos`' converge holds the two together at compile
    /// time.
    #[serde(rename = "watchdog-seconds")]
    pub watchdog_seconds: u64,
}

impl Machine {
    /// Returns what this cluster's units spell.
    ///
    /// # Examples
    ///
    /// ```
    /// use protocol::Machine;
    ///
    /// assert_eq!(Machine::declared().mesh_port, 8012);
    /// ```
    #[must_use]
    pub const fn declared() -> Self {
        Machine {
            broker_credential: "IGGY_ROOT_PASSWORD",
            broker_user: "IGGY_ROOT_USERNAME",
            cache: "127.0.0.1:8090",
            credential: Credential::NAME,
            log: "127.0.0.1:8012",
            mesh_port: 8012,
            sealed: "belmont-sealed.json",
            watchdog_seconds: 900,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `machine.json` is what the modules read, this type is what the programs
    // those modules start read, and the committed document is what the type
    // renders. A field added or renamed fails here until the document is
    // re-rendered.
    #[test]
    fn committed_document_is_what_the_type_renders() {
        assert_eq!(
            include_str!("../machine.json"),
            serde_json::to_string_pretty(&Machine::declared()).expect("rendering the machine")
                + "\n"
        );
    }
}
