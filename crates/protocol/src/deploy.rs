//! [`Deploy`], a builder's report of one build: a `Format` on the `deploy` topic, and `Display` as
//! one line.

use std::fmt;

use closure::Closure;
use identity::{Format, Host, Id};
use log::{Offset, Payload};
use serde::{Deserialize, Serialize};

/// A builder's report of one build: the host, the offset of the `Declaration` whose build of the
/// host's system it ran, and the closure of the system that `Declaration` names, or the build's
/// error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deploy {
    /// The host that runs the system.
    pub host: Id<Host>,
    /// The offset of the `Declaration` the system was built from.
    pub declaration: Offset,
    /// The closure of the built system, or why the build failed.
    pub result: Result<Closure, String>,
}

impl Format for Deploy {
    const NAME: &'static str = "a deploy";
    const VERSION: u32 = 2;
}

impl Payload for Deploy {
    const TOPIC: &'static str = "deploy";
    type Author = Host;
}

impl fmt::Display for Deploy {
    /// Writes `<host> from declaration <offset>: <closure>`, or
    /// `<host> from declaration <offset> failed: <error>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} from declaration {}", self.host, self.declaration)?;
        match &self.result {
            Ok(closure) => write!(f, ": {closure}"),
            Err(error) => write!(f, " failed: {}", error.escape_debug()),
        }
    }
}
