//! A host's snapshot schedule: the resource policy that snapshots its boot disk, the project's
//! policies and snapshots, and a policy's creation and change.
//!
//! The policy is `<locket>-<host>` in the host's region, snapshotting from midnight UTC. Its
//! snapshots are labelled with the locket's id and the host, and its retention deletes each, also
//! once the disk is gone (`APPLY_RETENTION_POLICY`).

use declaration::google_cloud::Schedule;
use google_cloud_compute_v1::model::{
    self, ResourcePolicy, ResourcePolicyDailyCycle, ResourcePolicyHourlyCycle,
    ResourcePolicySnapshotSchedulePolicy, ResourcePolicySnapshotSchedulePolicyRetentionPolicy,
    ResourcePolicySnapshotSchedulePolicySchedule,
    ResourcePolicySnapshotSchedulePolicySnapshotProperties, Snapshot,
};
use google_cloud_gax::paginator::Paginator as _;

use crate::http::Call;
use crate::mark;

use super::{Client, HOST_LABEL, called, last};

/// The hours in a day, the cycle of a daily schedule.
const DAY: u32 = 24;

/// When a schedule's cycle starts, in UTC.
const START: &str = "00:00";

/// Returns a policy's path below its project, `regions/<region>/resourcePolicies/<name>`, from a
/// link to it.
pub(super) fn path(link: &str) -> &str {
    link.find("regions/").map_or(link, |start| &link[start..])
}

/// Returns the schedule `policy` holds, when it states one in whole hours dividing a day or a
/// day, with whole days kept.
pub(super) fn schedule(policy: &ResourcePolicy) -> Option<Schedule> {
    let held = policy.snapshot_schedule_policy.as_ref()?;
    let cycle = held.schedule.as_ref()?;
    let hourly = (cycle.hourly_schedule.as_ref()).and_then(|cycle| cycle.hours_in_cycle);
    let daily = (cycle.daily_schedule.as_ref())
        .and_then(|cycle| cycle.days_in_cycle)
        .map(|days| days.saturating_mul(DAY.cast_signed()));
    let hours = u32::try_from(hourly.or(daily)?).ok()?;
    let kept = held.retention_policy.as_ref()?.max_retention_days?;
    Some(Schedule {
        hours,
        days: u32::try_from(kept).ok()?,
    })
}

/// Returns `schedule` as a policy's body states it.
fn body(schedule: Schedule) -> ResourcePolicySnapshotSchedulePolicy {
    let cycle = if schedule.hours == DAY {
        ResourcePolicySnapshotSchedulePolicySchedule::new().set_daily_schedule(
            ResourcePolicyDailyCycle::new()
                .set_days_in_cycle(1)
                .set_start_time(START),
        )
    } else {
        ResourcePolicySnapshotSchedulePolicySchedule::new().set_hourly_schedule(
            ResourcePolicyHourlyCycle::new()
                .set_hours_in_cycle(schedule.hours.cast_signed())
                .set_start_time(START),
        )
    };
    let retention = ResourcePolicySnapshotSchedulePolicyRetentionPolicy::new()
        .set_max_retention_days(schedule.days.cast_signed())
        .set_on_source_disk_delete(
            model::resource_policy_snapshot_schedule_policy_retention_policy::OnSourceDiskDelete::ApplyRetentionPolicy,
        );
    ResourcePolicySnapshotSchedulePolicy::new()
        .set_schedule(cycle)
        .set_retention_policy(retention)
}

impl Client<'_> {
    /// Returns each snapshot schedule of the project, of every region, with the scope that holds
    /// it; a resource policy of another type is not read.
    pub(super) async fn project_schedules(&self) -> Call<Vec<(String, ResourcePolicy)>> {
        let sdk = self.sdk().await?;
        let mut pages = sdk
            .resource_policies
            .aggregated_list()
            .set_project(&self.project)
            .by_page();
        let mut schedules = Vec::new();
        while let Some(page) = pages.next().await {
            for (scope, list) in called(page)?.items {
                let held = list.resource_policies.into_iter();
                let held = held.filter(|policy| policy.snapshot_schedule_policy.is_some());
                schedules.extend(held.map(|policy| (scope.clone(), policy)));
            }
        }
        Ok(schedules)
    }

    /// Returns each snapshot of the project.
    pub(super) async fn project_snapshots(&self) -> Call<Vec<Snapshot>> {
        let sdk = self.sdk().await?;
        let mut pages = sdk.snapshots.list().set_project(&self.project).by_page();
        let mut snapshots = Vec::new();
        while let Some(page) = pages.next().await {
            snapshots.extend(called(page)?.items);
        }
        Ok(snapshots)
    }

    /// Creates the snapshot schedule of `host` in `region` as `schedule`, its snapshots labelled
    /// with the locket's id and the host, and returns it as the project holds it.
    pub(super) async fn insert_schedule(
        &self,
        host: &str,
        region: &str,
        schedule: Schedule,
    ) -> Call<ResourcePolicy> {
        let sdk = self.sdk().await?;
        let name = &self.locket.named(host);
        let labels = [
            (mark::LABEL.to_owned(), self.locket.id.clone()),
            (HOST_LABEL.to_owned(), host.to_owned()),
        ];
        let properties =
            ResourcePolicySnapshotSchedulePolicySnapshotProperties::new().set_labels(labels);
        let policy = ResourcePolicy::new()
            .set_name(name)
            .set_description(self.locket.mark())
            .set_snapshot_schedule_policy(body(schedule).set_snapshot_properties(properties));
        let insert = sdk
            .resource_policies
            .insert()
            .set_project(&self.project)
            .set_region(region)
            .set_body(policy);
        self.done(insert.poller()).await?;
        self.get_schedule(region, name).await
    }

    /// Sets the schedule `name` in `region` to `schedule` in place, and returns it as the project
    /// holds it.
    pub(super) async fn patch_schedule(
        &self,
        region: &str,
        name: &str,
        schedule: Schedule,
    ) -> Call<ResourcePolicy> {
        let policy = ResourcePolicy::new()
            .set_name(name)
            .set_snapshot_schedule_policy(body(schedule));
        let patch = self
            .sdk()
            .await?
            .resource_policies
            .patch()
            .set_project(&self.project)
            .set_region(region)
            .set_resource_policy(name)
            .set_body(policy);
        self.done(patch.poller()).await?;
        self.get_schedule(region, name).await
    }

    /// Returns the schedule `name` in `region` as the project holds it.
    async fn get_schedule(&self, region: &str, name: &str) -> Call<ResourcePolicy> {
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
        called(held)
    }
}

/// Returns the region of `policy`, listed under `scope`.
pub(super) fn region(policy: &ResourcePolicy, scope: &str) -> String {
    last(policy.region.as_deref().unwrap_or(scope)).to_owned()
}
