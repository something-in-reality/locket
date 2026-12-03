//! A host's snapshot schedule: the resource policy that snapshots its boot disk, how it is
//! created and changed, and how a held one is read with the snapshots it made.
//!
//! The policy is `<locket>-<host>` in the host's region. Its snapshots are no kind of the
//! locket's: the policy's retention deletes each, also once the disk is gone
//! (`APPLY_RETENTION_POLICY`), and a deleted policy's snapshots stay for good. So a policy no
//! host declares is kept, noted, while a snapshot it made remains, and listed for removal once
//! none does.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use google_cloud_compute_v1::model::{
    self, ResourcePolicy, ResourcePolicyDailyCycle, ResourcePolicyHourlyCycle,
    ResourcePolicySnapshotSchedulePolicy, ResourcePolicySnapshotSchedulePolicyRetentionPolicy,
    ResourcePolicySnapshotSchedulePolicySchedule,
    ResourcePolicySnapshotSchedulePolicySnapshotProperties, Snapshot,
};
use google_cloud_gax::paginator::Paginator as _;
use serde::Deserialize;
use serde_json::Value as Json;

use crate::Error;
use crate::http::{Call, Failure};
use crate::kind::{Info, Step};
use crate::mark;
use crate::plan::{Fields, Listed, Note};
use crate::resource::Kind as ResourceKind;

use super::undeclared::{Collection, Found, Object};
use super::{Client, HOST_LABEL, Kind, LONGEST, called, last};

/// What the plan knows of a host's snapshot schedule.
pub(super) const INFO: Info = Info {
    replaced_by: &[REGION],
    ..Info::new(Step::Snapshots)
};

/// A snapshot schedule's fields.
pub(super) const REGION: &str = "region";
pub(super) const HOURS: &str = "hoursInCycle";
pub(super) const DAYS: &str = "maxRetentionDays";

/// The hours in a day, the cycle of a daily schedule.
const DAY: u32 = 24;

/// When a schedule's cycle starts, in UTC.
const START: &str = "00:00";

/// A host's snapshot schedule: its boot disk is snapshotted every `hours` from midnight UTC, a
/// divisor of a day, and each snapshot is kept `days`.
///
/// The `system` table states it as `snapshots = { every, keep }`: `every` is `1h` to `12h`
/// dividing a day, or `1d`; `keep` is whole days, as `14d`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Stated")]
pub struct Schedule {
    /// The hours between snapshots.
    pub hours: u32,
    /// The days each snapshot is kept.
    pub days: u32,
}

/// A schedule as the `system` table states it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    every: String,
    keep: String,
}

impl TryFrom<Stated> for Schedule {
    type Error = Error;

    fn try_from(Stated { every, keep }: Stated) -> Result<Schedule, Error> {
        let hours = match every.strip_suffix('h').map(str::parse::<u32>) {
            Some(Ok(hours)) if hours > 0 && hours < DAY && DAY.is_multiple_of(hours) => hours,
            _ if every == "1d" => DAY,
            _ => {
                return Err(Error::declared(format!(
                    "invalid snapshot interval `{every}`: expected `1h` to `12h` dividing a day, \
                     or `1d`"
                )));
            }
        };
        let days = match keep.strip_suffix('d').map(str::parse::<u32>) {
            Some(Ok(days)) if days > 0 => days,
            _ => {
                return Err(Error::declared(format!(
                    "invalid snapshot retention `{keep}`: expected whole days, as `14d`"
                )));
            }
        };
        Ok(Schedule { hours, days })
    }
}

/// The name of a snapshot of the project, as Compute Engine names one: a lower-case letter, then
/// lower-case letters, digits and `-`, ending in no `-`, at most 63 characters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct SnapshotName(String);

impl FromStr for SnapshotName {
    type Err = Error;

    /// # Errors
    ///
    /// [`Error::Declared`] for any other text.
    fn from_str(text: &str) -> Result<SnapshotName, Error> {
        let valid = text.len() <= LONGEST
            && text.starts_with(|c: char| c.is_ascii_lowercase())
            && !text.ends_with('-')
            && text
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if valid {
            Ok(SnapshotName(text.to_owned()))
        } else {
            Err(Error::declared(format!(
                "invalid snapshot `{text}`: expected a Compute Engine name, a lower-case letter \
                 then lower-case letters, digits and `-`"
            )))
        }
    }
}

impl TryFrom<String> for SnapshotName {
    type Error = Error;

    fn try_from(text: String) -> Result<SnapshotName, Error> {
        text.parse()
    }
}

impl fmt::Display for SnapshotName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Returns the fields a host's `schedule` in `region` declares.
pub(super) fn fields(region: &str, schedule: Schedule) -> Fields<Json> {
    Fields::from([
        (String::from(REGION), Json::from(region)),
        (String::from(HOURS), Json::from(schedule.hours)),
        (String::from(DAYS), Json::from(schedule.days)),
    ])
}

/// Returns a policy's path below its project, `regions/<region>/resourcePolicies/<name>`, from a
/// link to it.
pub(super) fn path(link: &str) -> &str {
    link.find("regions/").map_or(link, |start| &link[start..])
}

impl Client<'_> {
    /// Returns each snapshot schedule of the project and what the locket's made: a schedule the
    /// locket declares in `scope`, noted with its snapshots; one it no longer declares, kept and
    /// noted while a snapshot it made remains, else listed; and one of no mark, undeclared.
    /// A resource policy of another type is not read.
    pub(super) async fn schedules(&self, scope: &[&Kind]) -> Call<Found> {
        let sdk = self.sdk().await?;
        let made = self.snapshots().await?;
        let mut pages = sdk
            .resource_policies
            .aggregated_list()
            .set_project(&self.project)
            .by_page();
        let mut found = Found::default();
        while let Some(page) = pages.next().await {
            let page = called(page)?;
            let held = page.items.into_iter().flat_map(|(scope, list)| {
                list.resource_policies
                    .into_iter()
                    .map(move |held| (scope.clone(), held))
            });
            for (region, held) in held {
                if held.snapshot_schedule_policy.is_none() {
                    continue;
                }
                let Some(listed) = self.schedule(held.clone()) else {
                    let object = Object::new(
                        Collection::ResourcePolicy,
                        Some(held.region.as_deref().unwrap_or(&region)),
                        held.name.as_deref(),
                        held.description.as_deref(),
                        &HashMap::new(),
                    );
                    self.sort(object, &mut found);
                    continue;
                };
                let ResourceKind::GoogleCloud(kind) = &listed.kind else {
                    unreachable!("a schedule is listed as a Google Cloud kind");
                };
                let link = held.self_link.as_deref().unwrap_or_default();
                let mut snapshots: Vec<&Snapshot> = (made.iter())
                    .filter(|snapshot| {
                        let source = snapshot.source_snapshot_schedule_policy.as_deref();
                        source.is_some_and(|source| path(source) == path(link))
                    })
                    .collect();
                snapshots.sort_by(|a, b| a.creation_timestamp.cmp(&b.creation_timestamp));
                let declared = scope.contains(&kind);
                if let Some(newest) = snapshots.last() {
                    let count = match snapshots.len() {
                        1 => String::from("1 snapshot"),
                        count => format!("{count} snapshots"),
                    };
                    let newest = format!(
                        "{count}, the newest `{}` of {}",
                        newest.name.as_deref().unwrap_or_default(),
                        newest.creation_timestamp.as_deref().unwrap_or_default()
                    );
                    found.notes.insert(if declared {
                        Note {
                            kind: Some(listed.kind.clone()),
                            text: format!("holds {newest}"),
                        }
                    } else {
                        Note {
                            kind: None,
                            text: format!(
                                "project `{}` keeps `{kind}`, which no host declares, until its \
                                 last snapshot expires; it holds {newest}",
                                self.project
                            ),
                        }
                    });
                }
                if declared || snapshots.is_empty() {
                    found.listed.push(listed);
                }
            }
        }
        Ok(found)
    }

    /// Returns each snapshot of the project.
    async fn snapshots(&self) -> Call<Vec<Snapshot>> {
        let sdk = self.sdk().await?;
        let mut pages = sdk.snapshots.list().set_project(&self.project).by_page();
        let mut snapshots = Vec::new();
        while let Some(page) = pages.next().await {
            snapshots.extend(called(page)?.items);
        }
        Ok(snapshots)
    }

    /// Returns the schedule as the plan holds it, when it is the locket's: its region, the hours
    /// between snapshots and the days each is kept.
    pub(super) fn schedule(&self, policy: ResourcePolicy) -> Option<Listed> {
        let host = self.owned(policy.name.as_deref(), policy.description.as_deref())?;
        let name = policy.name.unwrap_or_default();
        let region = last(policy.region.as_deref().unwrap_or_default()).to_owned();
        let held = policy.snapshot_schedule_policy.unwrap_or_default();
        let schedule = held.schedule.unwrap_or_default();
        let hourly = schedule
            .hourly_schedule
            .and_then(|cycle| cycle.hours_in_cycle);
        let daily = (schedule.daily_schedule)
            .and_then(|cycle| cycle.days_in_cycle)
            .map(|days| days.saturating_mul(DAY.cast_signed()));
        let days = held
            .retention_policy
            .and_then(|kept| kept.max_retention_days);
        let mut fields = Fields::from([(String::from(REGION), Json::from(region.clone()))]);
        fields.extend(
            hourly
                .or(daily)
                .map(|hours| (String::from(HOURS), Json::from(hours))),
        );
        fields.extend(days.map(|days| (String::from(DAYS), Json::from(days))));
        Some(Listed {
            id: format!("{region}/{name}"),
            kind: ResourceKind::GoogleCloud(Kind::Snapshots { host }),
            fields,
        })
    }

    /// Returns the schedule and retention of `fields`, as a policy's body states them.
    fn policy(fields: &Fields<Json>) -> Call<ResourcePolicySnapshotSchedulePolicy> {
        let number = |field: &str| {
            fields
                .get(field)
                .and_then(Json::as_u64)
                .and_then(|value| i32::try_from(value).ok())
                .ok_or_else(|| Failure::Refused(format!("`{field}` of a schedule missing")))
        };
        let (hours, days) = (number(HOURS)?, number(DAYS)?);
        let schedule = if hours == DAY.cast_signed() {
            ResourcePolicySnapshotSchedulePolicySchedule::new().set_daily_schedule(
                ResourcePolicyDailyCycle::new()
                    .set_days_in_cycle(1)
                    .set_start_time(START),
            )
        } else {
            ResourcePolicySnapshotSchedulePolicySchedule::new().set_hourly_schedule(
                ResourcePolicyHourlyCycle::new()
                    .set_hours_in_cycle(hours)
                    .set_start_time(START),
            )
        };
        let retention = ResourcePolicySnapshotSchedulePolicyRetentionPolicy::new()
            .set_max_retention_days(days)
            .set_on_source_disk_delete(
                model::resource_policy_snapshot_schedule_policy_retention_policy::OnSourceDiskDelete::ApplyRetentionPolicy,
            );
        Ok(ResourcePolicySnapshotSchedulePolicy::new()
            .set_schedule(schedule)
            .set_retention_policy(retention))
    }

    /// Creates the snapshot schedule of `host` with `fields`, its snapshots labelled with the
    /// locket's id and the host, and returns it as held.
    pub(super) async fn create_schedule(&self, host: &str, fields: &Fields<Json>) -> Call<Listed> {
        let sdk = self.sdk().await?;
        let name = &self.locket.named(host);
        let region = (fields.get(REGION).and_then(Json::as_str))
            .ok_or_else(|| Failure::Refused(format!("`{REGION}` of schedule `{name}` missing")))?;
        let labels = [
            (mark::LABEL.to_owned(), self.locket.id.clone()),
            (HOST_LABEL.to_owned(), host.to_owned()),
        ];
        let body = ResourcePolicy::new()
            .set_name(name)
            .set_description(self.locket.mark())
            .set_snapshot_schedule_policy(Client::policy(fields)?.set_snapshot_properties(
                ResourcePolicySnapshotSchedulePolicySnapshotProperties::new().set_labels(labels),
            ));
        let insert = sdk
            .resource_policies
            .insert()
            .set_project(&self.project)
            .set_region(region)
            .set_body(body);
        self.done(insert.poller()).await?;
        self.held_schedule(region, name).await
    }

    /// Sets the schedule held as `held` to `fields`, its schedule and retention changed in place.
    pub(super) async fn update_schedule(
        &self,
        held: &Listed,
        fields: &Fields<Json>,
    ) -> Call<Listed> {
        let (region, name) = held
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("schedule `{}` has no region", held.id)))?;
        let mut declared = held.fields.clone();
        declared.extend(fields.clone());
        let body = ResourcePolicy::new()
            .set_name(name)
            .set_snapshot_schedule_policy(Client::policy(&declared)?);
        let patch = self
            .sdk()
            .await?
            .resource_policies
            .patch()
            .set_project(&self.project)
            .set_region(region)
            .set_resource_policy(name)
            .set_body(body);
        self.done(patch.poller()).await?;
        self.held_schedule(region, name).await
    }

    /// Returns the schedule `name` in `region` as held.
    async fn held_schedule(&self, region: &str, name: &str) -> Call<Listed> {
        let held = self
            .sdk()
            .await?
            .resource_policies
            .get()
            .set_project(&self.project)
            .set_region(region)
            .set_resource_policy(name)
            .send()
            .await;
        self.schedule(called(held)?)
            .ok_or_else(|| Failure::Unknown(format!("schedule `{name}` is not the locket's")))
    }
}
