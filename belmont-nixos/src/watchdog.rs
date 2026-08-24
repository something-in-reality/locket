//! The daemon's report to the service manager. `WatchdogSec=` on the unit
//! bounds how long this daemon may go without stepping, and a bound that
//! passes is a restart rather than a unit sitting green with a wedged process
//! behind it.
//!
//! The converge loop reports, because it is the loop every host runs and it
//! runs on a pace ([`crate::converge`]'s tick). A step is a pass completed or a
//! round attempted, and a round is attempted whether or not a log answers, so
//! a log outage reads as a daemon still working rather than a wedged one. The
//! builder's pass is hours by design and cannot report on any pace worth
//! setting, so it does not.

use std::sync::Arc;

use belmont_log::{Dial, Log};
use futures_util::future::BoxFuture;

use crate::log::LogDialer;

/// Reports this daemon still stepping.
///
/// A no-op where no manager asked for one: `$NOTIFY_SOCKET` is the whole of
/// what enables the report, so a daemon run from a shell reports nothing. A
/// report the manager does not take is dropped, because the unit's
/// `WatchdogSec=` is the authority on what happens next and this process has
/// nothing to add to it.
pub(crate) fn alive() {
    sd_notify::notify(&[sd_notify::NotifyState::Watchdog]).ok();
}

/// The converge task's way to the log, reporting this daemon alive on every
/// round it attempts.
///
/// Every round dials, whether or not a log answers, so a report rides the
/// dial: an outage the loop is waiting out is a daemon that is still working,
/// and only a loop that has stopped going round stops reporting.
#[derive(Debug)]
pub(crate) struct Reporting(pub(crate) Arc<LogDialer>);

impl Dial for Reporting {
    fn dial(&self) -> BoxFuture<'_, Result<Log, Box<dyn std::error::Error + Send + Sync>>> {
        alive();
        Dial::dial(&*self.0)
    }
}
