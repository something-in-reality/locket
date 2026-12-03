//! A host's snapshot schedule: the resource policy `<locket>-<host>` in the host's region that
//! snapshots its boot disk ([`Schedule`]), and each snapshot schedule of no mark, which nothing
//! declares.
//!
//! A schedule's snapshots are no kind of the locket's: its retention deletes each, also once the
//! disk is gone, and a deleted schedule's snapshots stay for good. So a schedule no host declares
//! is kept, noted, while a snapshot it made remains, and listed for deletion once none does.

use declaration::google_cloud::Schedule;
use google_cloud_compute_v1::model::{ResourcePolicy, Snapshot};
use serde::Serialize;

use super::{Found, GoogleCloud, Key, declared, marked};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::Collection;
use crate::google_cloud::snapshots::{path, region, schedule};
use crate::http::{Call, Failure};

/// The snapshot schedule of a host, `<locket>-<host>`.
#[derive(Debug, Clone, Copy)]
pub struct SnapshotSchedule;

/// A snapshot schedule's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleState {
    /// Its region, the host's.
    pub region: String,
    /// The hours between snapshots, from midnight UTC; `None` where it states none locket reads.
    pub hours_in_cycle: Option<u32>,
    /// The days each snapshot is kept; `None` where it states none locket reads.
    pub max_retention_days: Option<u32>,
}

impl ScheduleState {
    /// Returns the state of `policy`, listed under `scope`.
    fn of(policy: &ResourcePolicy, scope: &str) -> ScheduleState {
        let held = schedule(policy);
        ScheduleState {
            region: region(policy, scope),
            hours_in_cycle: held.map(|held| held.hours),
            max_retention_days: held.map(|held| held.days),
        }
    }

    /// Returns its schedule, where it states one.
    fn schedule(&self) -> Call<Schedule> {
        match (self.hours_in_cycle, self.max_retention_days) {
            (Some(hours), Some(days)) => Ok(Schedule { hours, days }),
            _ => Err(Failure::Refused(String::from("a schedule states no cycle"))),
        }
    }
}

/// Returns `policy`, listed under `scope`, as held at `key`.
fn held(key: Key, policy: &ResourcePolicy, scope: &str) -> Held<SnapshotSchedule> {
    let state = ScheduleState::of(policy, scope);
    Held {
        key,
        id: format!(
            "{}/{}",
            state.region,
            policy.name.as_deref().unwrap_or_default()
        ),
        state,
    }
}

/// Returns the snapshots of `snapshots` that `policy` made, oldest first.
fn made<'a>(policy: &ResourcePolicy, snapshots: &'a [Snapshot]) -> Vec<&'a Snapshot> {
    let link = policy.self_link.as_deref().unwrap_or_default();
    let mut made: Vec<&Snapshot> = (snapshots.iter())
        .filter(|snapshot| {
            let source = snapshot.source_snapshot_schedule_policy.as_deref();
            source.is_some_and(|source| path(source) == path(link))
        })
        .collect();
    made.sort_by(|a, b| a.creation_timestamp.cmp(&b.creation_timestamp));
    made
}

impl Kind for SnapshotSchedule {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = ScheduleState;

    const NAME: &'static str = "snapshots";

    /// Each cloud host's schedule that states one, in its region.
    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<ScheduleState>)>, Refused> {
        let (_, hosts) = declared(cx)?;
        Ok(hosts
            .into_iter()
            .filter_map(|host| {
                let schedule = host.snapshots?;
                let state = ScheduleState {
                    region: host.zone.region().to_owned(),
                    hours_in_cycle: Some(schedule.hours),
                    max_retention_days: Some(schedule.days),
                };
                Some((Key::Marked(host.name.clone()), Known::Now(state)))
            })
            .collect())
    }

    /// Another region needs a new schedule.
    fn replaces(held: &ScheduleState, desired: &ScheduleState) -> bool {
        held.region != desired.region
    }

    /// Lists the schedules of the project: one `declared` holds, noting its snapshots; one of the
    /// locket's it does not, kept and noted while a snapshot it made remains; and each of no
    /// mark.
    async fn list(
        c: &Client<'_, Self>,
        declared: &[(Key, Known<ScheduleState>)],
    ) -> Call<Listing<Self>> {
        let (schedules, snapshots) =
            futures_util::try_join!(c.project_schedules(), c.project_snapshots())?;
        let mut kept = Vec::new();
        let mut notes = Vec::new();
        let found = schedules.iter().map(|(scope, policy)| {
            let name = policy.name.clone().unwrap_or_default();
            let own = c.locket.host(&name).map(str::to_owned);
            let ours = marked(policy.description.as_deref()).as_deref() == Some(&c.locket.id);
            if let (true, Some(host)) = (ours, &own) {
                let key = Key::Marked(host.clone());
                let made = made(policy, &snapshots);
                let stated = declared.iter().any(|(declared, _)| *declared == key);
                if let Some(newest) = made.last() {
                    let count = match made.len() {
                        1 => String::from("1 snapshot"),
                        count => format!("{count} snapshots"),
                    };
                    let newest = format!(
                        "{count}, the newest `{}` of {}",
                        newest.name.as_deref().unwrap_or_default(),
                        newest.creation_timestamp.as_deref().unwrap_or_default()
                    );
                    notes.push(match stated {
                        true => format!("`{key}` holds {newest}"),
                        false => {
                            kept.push(name.clone());
                            format!(
                                "`{key}` is declared by no host and kept until its last \
                                 snapshot expires; it holds {newest}"
                            )
                        }
                    });
                }
            }
            Found {
                own,
                id: format!("{}/{name}", region(policy, scope)),
                state: ScheduleState::of(policy, scope),
                location: Some(region(policy, scope)),
                mark: marked(policy.description.as_deref()),
                google: false,
                name,
            }
        });
        let found: Vec<Found<ScheduleState>> = found.collect();
        let found = found
            .into_iter()
            .filter(|found| !kept.contains(&found.name));
        let mut listing = c.sorted(found)?;
        listing.notes.extend(notes);
        Ok(listing)
    }

    async fn create(c: &Client<'_, Self>, key: &Key, desired: &ScheduleState) -> Call<Held<Self>> {
        let policy = (c.insert_schedule(key.host(), &desired.region, desired.schedule()?)).await?;
        Ok(held(key.clone(), &policy, &desired.region))
    }

    /// Sets the schedule's cycle and retention in place.
    async fn update(
        c: &Client<'_, Self>,
        held_: &Held<Self>,
        desired: &ScheduleState,
    ) -> Call<Held<Self>> {
        let (region, name) = held_
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("schedule `{}` has no region", held_.key)))?;
        let policy = c.patch_schedule(region, name, desired.schedule()?).await?;
        Ok(held(held_.key.clone(), &policy, region))
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        let (region, name) = held
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("schedule `{}` has no region", held.key)))?;
        c.remove(Collection::ResourcePolicy, Some(region), name)
            .await
    }
}
