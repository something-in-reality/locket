//! `locket:kernel@1`: what a kernel answers about itself.
//!
//! Every kernel handles this package under the component name [`NAME`]. An operator sends it.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::Hash;
use crate::declaration::Declaration;

/// The component name a kernel handles its own package under.
pub const NAME: &str = "kernel";

/// A request of a kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Request {
    /// Returns what the kernel runs. Gets [`Response::Status`].
    Status,
    /// Hands the kernel a declaration to apply until it reads one from `log`: how the first host
    /// of a locket, which is to run `log`, learns what to run. Gets [`Response::Declared`].
    Declare(Box<Declaration>),
}

impl crate::Request for Request {
    const PACKAGE: &'static str = "locket:kernel@1";
    type Response = Response;
}

/// A response of a kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Response {
    /// What the kernel runs.
    Status(Status),
    /// The declaration is being applied.
    Declared,
}

/// What a kernel runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Status {
    /// The host's name.
    pub host: String,
    /// The kernel's version.
    pub version: String,
    /// The offset of the declaration it applies; `None` where an operator handed it one, or it
    /// has none.
    pub declaration: Option<u64>,
    /// Each component the declaration places on the host.
    pub components: Vec<Component>,
}

/// A component on a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Component {
    /// Its name.
    pub name: String,
    /// The hash of the WebAssembly loaded; `None` until it is known.
    pub hash: Option<Hash>,
    /// Whether it runs.
    pub state: State,
}

/// Whether a component runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum State {
    /// It serves requests.
    Running,
    /// It is not loaded yet, and why: its build or its blob is awaited.
    Waiting(String),
    /// It trapped or failed to load, and is restarted with backoff.
    Restarting(String),
}
