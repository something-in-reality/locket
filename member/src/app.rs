//! The app role: the runtime host seated on the log, one consume loop per
//! app the lock places on this member. Until the store leg gives artifacts a
//! source, placement is reported loudly and nothing runs.

use tracing::warn;

use crate::config::App;

/// Report every app the lock places on this member — placement is by roster
/// name, never hostname. The store leg replaces this body with artifact
/// resolution and the consume loop; the seam is already the final shape.
pub fn placed(apps: &[App], name: &str) {
    for app in apps.iter().filter(|a| a.hosts.iter().any(|h| h == name)) {
        warn!(
            app = %app.name,
            "placed on this member, but app artifacts have no source until the store leg — not running"
        );
    }
}
