//! The app role: the apps the lock places on this member. Artifacts have no
//! source, so placement is reported and nothing runs.

use tracing::warn;

use crate::config::App;

/// Report every app the lock places on this member — placement is by roster
/// name, never hostname.
pub fn placed(apps: &[App], name: &str) {
    for app in apps.iter().filter(|a| a.hosts.iter().any(|h| h == name)) {
        warn!(
            app = %app.name,
            "placed on this member, but app artifacts have no source — not running"
        );
    }
}
