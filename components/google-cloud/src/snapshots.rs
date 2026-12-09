//! A machine's snapshot schedule: the resource policy that snapshots its boot disk, and what a
//! machine's settings state of it.
//!
//! A machine states a schedule as its settings `snapshots.every`, the period between snapshots
//! from midnight UTC, whole hours that divide a day or a day; and `snapshots.keep`, the whole days
//! each snapshot is kept: `snapshots = { every = "1d", keep = "14d" }` in `locket.toml`. The
//! schedule is the resource policy `<locket>-<host>` of the machine's region, which carries the
//! locket's mark as its description, labels each snapshot with the locket and the host, and
//! deletes each snapshot once kept, also once the disk is gone. A machine holds the schedule
//! where its boot disk is under that policy.

use std::collections::BTreeMap;

use jiff::{Span, SpanRelativeTo};
use locket::{Error, Result};
use serde_json::{Value, json};

use crate::machine::{HOST, LOCKET, last, region};
use crate::wire::{Disk, ResourcePolicy};

/// The setting of the period between a machine's snapshots.
pub(crate) const EVERY: &str = "snapshots.every";

/// The setting of the days a machine's snapshots are kept.
pub(crate) const KEEP: &str = "snapshots.keep";

/// The hours in a day.
const DAY: u32 = 24;

/// The seconds in an hour.
const HOUR: i64 = 60 * 60;

/// When a schedule's cycle starts, in UTC.
const START: &str = "00:00";

/// A snapshot schedule: a snapshot every `hours`, from midnight UTC, each kept `days`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Schedule {
    /// The hours between snapshots, which divide a day.
    pub(crate) hours: u32,
    /// The days each snapshot is kept.
    pub(crate) days: u32,
}

impl Schedule {
    /// Returns the schedule `settings`, the settings of `what`, state, or `None` where they state
    /// none.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where they state one of [`EVERY`] and [`KEEP`] without the other, or a
    /// period no schedule takes.
    pub(crate) fn stated(settings: &BTreeMap<String, String>, what: &str) -> Result<Option<Self>> {
        let (every, keep) = match (settings.get(EVERY), settings.get(KEEP)) {
            (None, None) => return Ok(None),
            (Some(every), Some(keep)) => (every, keep),
            (Some(_), None) | (None, Some(_)) => {
                return Err(Error::Reject(format!(
                    "{what} states one of `{EVERY}` and `{KEEP}` without the other"
                )));
            }
        };
        let refused = |setting: &str, value: &str, expected: &str| {
            Error::Reject(format!(
                "{what} states `{setting}` `{value}`, not {expected}"
            ))
        };
        let hours = whole_hours(every)
            .filter(|&hours| hours > 0 && hours <= DAY && DAY.is_multiple_of(hours))
            .ok_or_else(|| {
                refused(
                    EVERY,
                    every,
                    "whole hours that divide a day, as `4h` or `1d`",
                )
            })?;
        let days = whole_hours(keep)
            .filter(|&kept| kept > 0 && kept.is_multiple_of(DAY))
            .map(|kept| kept / DAY)
            .ok_or_else(|| refused(KEEP, keep, "whole days, as `14d`"))?;
        Ok(Some(Schedule { hours, days }))
    }

    /// Returns the schedule as a machine's settings state it: [`EVERY`] as `1d` or hours, as
    /// `4h`, and [`KEEP`] as days, as `14d`.
    pub(crate) fn settings(self) -> [(String, String); 2] {
        let every = if self.hours == DAY {
            "1d".to_owned()
        } else {
            format!("{}h", self.hours)
        };
        [
            (EVERY.to_owned(), every),
            (KEEP.to_owned(), format!("{}d", self.days)),
        ]
    }

    /// Returns the schedule `policy` holds, where it holds one in whole hours or a day, with
    /// whole days kept.
    pub(crate) fn of(policy: &ResourcePolicy) -> Option<Schedule> {
        let held = policy.snapshot_schedule_policy.as_ref()?;
        let cycle = held.schedule.as_ref()?;
        let hourly = cycle
            .hourly_schedule
            .as_ref()
            .and_then(|cycle| cycle.hours_in_cycle);
        let daily = cycle
            .daily_schedule
            .as_ref()
            .and_then(|cycle| cycle.days_in_cycle);
        let hours = hourly.or(daily.map(|days| days.saturating_mul(DAY)))?;
        let days = held.retention_policy.as_ref()?.max_retention_days?;
        Some(Schedule { hours, days })
    }
}

/// Returns the whole hours `text`, a period as jiff writes a span (`4h`, `1d`), spans, a day
/// being 24 hours.
fn whole_hours(text: &str) -> Option<u32> {
    let span = text.parse::<Span>().ok()?;
    let seconds = span
        .to_duration(SpanRelativeTo::days_are_24_hours())
        .ok()?
        .as_secs();
    if seconds % HOUR != 0 {
        return None;
    }
    u32::try_from(seconds / HOUR).ok()
}

/// Returns the body of the resource policy `name` that snapshots the boot disk of `host` on
/// `schedule`, for the locket `locket`.
pub(crate) fn policy(name: &str, host: &str, locket: &str, schedule: Schedule) -> Value {
    let cycle = if schedule.hours == DAY {
        json!({ "dailySchedule": { "daysInCycle": 1, "startTime": START } })
    } else {
        json!({ "hourlySchedule": { "hoursInCycle": schedule.hours, "startTime": START } })
    };
    json!({
        "name": name,
        "description": provider::mark(locket),
        "snapshotSchedulePolicy": {
            "schedule": cycle,
            "retentionPolicy": {
                "maxRetentionDays": schedule.days,
                "onSourceDiskDelete": "APPLY_RETENTION_POLICY",
            },
            "snapshotProperties": { "labels": { LOCKET: locket, HOST: host } },
        },
    })
}

/// Returns whether the locket `locket` made `policy`: it carries the locket's mark.
pub(crate) fn marked(policy: &ResourcePolicy, locket: &str) -> bool {
    policy.description.as_deref() == Some(provider::mark(locket).as_str())
}

/// Returns whether `disk` is under the resource policy `name`.
pub(crate) fn attached(disk: &Disk, name: &str) -> bool {
    disk.resource_policies.iter().any(|link| last(link) == name)
}

/// Returns the schedule the boot disk `name` of `zone` holds, of `disks`: the one of the
/// locket's policy of its name in the zone's region, of `policies`, where the disk is under it.
pub(crate) fn held(
    name: &str,
    zone: &str,
    locket: &str,
    disks: &[Disk],
    policies: &[ResourcePolicy],
) -> Option<Schedule> {
    let disk = disks
        .iter()
        .find(|disk| disk.name == name && last(&disk.zone) == zone)?;
    if !attached(disk, name) {
        return None;
    }
    let region = region(zone);
    let policy = policies.iter().find(|policy| {
        policy.name == name && last(&policy.region) == region && marked(policy, locket)
    })?;
    Schedule::of(policy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(every: &str, keep: &str) -> BTreeMap<String, String> {
        BTreeMap::from([(EVERY.into(), every.into()), (KEEP.into(), keep.into())])
    }

    // A schedule is whole hours dividing a day, or a day, and whole days kept, written either
    // way a span is; it reads back from the policy written of it.
    #[test]
    fn a_schedule_is_whole_hours_dividing_a_day_and_whole_days() {
        let stated = |every, keep| Schedule::stated(&settings(every, keep), "machine `forge`");
        let daily = Schedule {
            hours: 24,
            days: 14,
        };
        assert_eq!(stated("1d", "14d"), Ok(Some(daily)));
        assert_eq!(stated("24h", "14 days"), Ok(Some(daily)));
        assert_eq!(stated("4h", "2d"), Ok(Some(Schedule { hours: 4, days: 2 })));
        for (every, keep) in [
            ("5h", "14d"),
            ("0h", "1d"),
            ("2d", "1d"),
            ("4h", "36h"),
            ("x", "1d"),
        ] {
            assert!(
                matches!(stated(every, keep), Err(Error::Reject(_))),
                "{every} {keep}"
            );
        }
        let alone = BTreeMap::from([(EVERY.into(), "1d".into())]);
        assert!(matches!(
            Schedule::stated(&alone, "x"),
            Err(Error::Reject(_))
        ));
        assert_eq!(Schedule::stated(&BTreeMap::new(), "x"), Ok(None));
        let written: BTreeMap<String, String> = daily.settings().into();
        assert_eq!(written, settings("1d", "14d"));
        for schedule in [daily, Schedule { hours: 4, days: 2 }] {
            let mut body = policy("home-forge", "forge", "home", schedule);
            body["region"] = json!("regions/us-central1");
            let held: ResourcePolicy = serde_json::from_value(body).expect("a policy");
            assert_eq!(Schedule::of(&held), Some(schedule));
            assert!(marked(&held, "home") && !marked(&held, "work"));
        }
    }
}
