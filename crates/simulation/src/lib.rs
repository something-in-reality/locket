//! A locket in one process: the kernels of its hosts and of the operator ([`Hosts`]), on a network
//! in memory, with a stand-in for each system outside the locket.
//!
//! The kernels, the components and the database are the locket's own. Every other part of a
//! simulation is a typed stand-in whose state a caller sets and reads: nix ([`Nix`]), which
//! evaluates the locket's directory to the [`Files`] it is given; each host's machine
//! ([`Machine`]); the vendors' APIs ([`vendors`]); the ACME directory ([`acme`]); DNS ([`Dns`]);
//! and the network that serves `wasi:sockets` ([`Net`]), on which each host has its addresses and
//! its own loopback, and the internet's services answer at [`SERVICES`] over TLS from the ACME
//! directory's CA. A name resolves as the records that the locket's providers wrote give it.
//!
//! A simulation runs on tokio's clock ([`Paused`]). On the runtime of [`run()`], whose clock is
//! paused and whose randomness is drawn from a seed, it is a function of its [`Parts`]: each key
//! derives from [`Parts::root`], and the vendors' failures and each component's randomness from
//! [`Parts::seed`].

pub mod acme;
pub mod client;
mod clock;
mod error;
mod hosts;
mod hypervisor;
mod image;
mod internet;
mod logins;
pub mod machine;
mod nix;
mod programs;
mod release;
mod runtime;
mod serve;
mod sockets;
mod tasks;
pub mod vendors;

pub use clock::Paused;
pub use error::{Error, Result};
pub use hosts::{Applied, Endpoints, Hosts, Installed, Line, Parts};
pub use hypervisor::{Guest, Hypervisor};
pub use image::published;
pub use internet::{Connection, Dns, Listener, Net, SERVICES, Vendors};
pub use machine::Machine;
pub use nix::{Boot, Files, Nix};
pub use programs::Programs;
pub use release::{components, point, release};
pub use runtime::run;
pub use tasks::Tasks;
