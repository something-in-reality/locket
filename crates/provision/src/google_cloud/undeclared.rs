//! The objects of a project locket did not create, of the kinds it manages: each is listed as
//! [`Kind::Undeclared`], which nothing declares, so the plan removes it.
//!
//! An object belongs to the locket its mark names: the description `locket <id>` of a Compute
//! object, or the label `locket-cluster` of a bucket. The locket's own are read as their kinds;
//! a locket of the same chain's are left to it; an object of any other locket fails the read,
//! named, so nothing in the project changes. An object without a mark is the project's
//! undeclared, except one Google made for a service of its own: an object labelled `goog-*`, an
//! instance a managed instance group made (metadata `created-by`), and a GKE or Kubernetes
//! firewall rule (`gke-*`, `k8s-*`), which is noted and left. A network's own subnets go with an
//! auto-mode network; a custom-mode network's are listed and deleted before it. A disk is listed
//! while no instance uses it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use google_cloud_compute_v1::model::Disk;
use google_cloud_gax::paginator::Paginator as _;
use reqwest::Url;
use serde::Deserialize;

use crate::google;
use crate::http::{Answer, Call, Failure};
use crate::kind::{Info, Step};
use crate::plan::{Fields, Listed, Note};
use crate::resource::Kind as ResourceKind;

use super::staging::Storage;
use super::{Client, Kind, called, last};
use crate::mark;

/// A kind of object locket manages in a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display)]
#[strum(serialize_all = "snake_case")]
pub enum Collection {
    /// A VPC network.
    Network,
    /// A subnet of a custom-mode network.
    Subnetwork,
    /// A static address.
    Address,
    /// A firewall rule.
    Firewall,
    /// A snapshot schedule.
    ResourcePolicy,
    /// A VM instance.
    Instance,
    /// A disk no instance uses.
    Disk,
    /// An image.
    Image,
    /// A Cloud Storage bucket.
    Bucket,
}

impl Collection {
    /// Returns the step its objects are created in, whose deletion removes them: an instance's
    /// before the snapshot schedules, firewall rules, addresses, subnets and network it uses.
    pub(super) fn step(self) -> Step {
        match self {
            Collection::Network => Step::Network,
            Collection::Subnetwork => Step::Subnetwork,
            Collection::Address => Step::Address,
            Collection::Firewall => Step::Firewall,
            Collection::ResourcePolicy => Step::Snapshots,
            Collection::Instance | Collection::Disk => Step::Instance,
            Collection::Image | Collection::Bucket => Step::Staging,
        }
    }
}

/// Returns what the plan knows of an undeclared object of `collection`: it is removed in the
/// step its collection is created in.
pub(super) fn info(collection: Collection) -> &'static Info {
    const fn undeclared(step: Step) -> Info {
        Info::new(step)
    }
    const NETWORK: Info = undeclared(Step::Network);
    const SUBNETWORK: Info = undeclared(Step::Subnetwork);
    const ADDRESS: Info = undeclared(Step::Address);
    const FIREWALL: Info = undeclared(Step::Firewall);
    const SNAPSHOTS: Info = undeclared(Step::Snapshots);
    const INSTANCE: Info = undeclared(Step::Instance);
    const STAGING: Info = undeclared(Step::Staging);
    match collection.step() {
        Step::Network => &NETWORK,
        Step::Subnetwork => &SUBNETWORK,
        Step::Address => &ADDRESS,
        Step::Firewall => &FIREWALL,
        Step::Snapshots => &SNAPSHOTS,
        Step::Instance => &INSTANCE,
        _ => &STAGING,
    }
}

/// An object of a project as its list gives it, not one of the locket's own kinds.
pub(super) struct Object<'a> {
    /// Its kind.
    pub(super) collection: Collection,
    /// Its region or zone; `None` for a global object.
    pub(super) location: Option<String>,
    /// Its name.
    pub(super) name: String,
    /// The id of the locket its mark names, when marked.
    pub(super) mark: Option<&'a str>,
    /// Whether Google made it for a service of its own.
    pub(super) google: bool,
}

impl<'a> Object<'a> {
    /// Returns the object of `collection` named `name` at `location`, of the mark of
    /// `description`, made by Google when `labels` holds a `goog-*` key.
    pub(super) fn new(
        collection: Collection,
        location: Option<&str>,
        name: Option<&str>,
        description: Option<&'a str>,
        labels: &HashMap<String, String>,
    ) -> Self {
        Object {
            collection,
            location: location.map(|location| last(location).to_owned()),
            name: name.unwrap_or_default().to_owned(),
            mark: description.and_then(mark::id),
            google: labels.keys().any(|key| key.starts_with("goog-")),
        }
    }

    /// Returns the object, made by Google also when `google`.
    pub(super) fn google(self, google: bool) -> Self {
        Object {
            google: self.google || google,
            ..self
        }
    }

    /// Returns its kind as undeclared.
    fn kind(&self) -> Kind {
        Kind::Undeclared {
            collection: self.collection,
            location: self.location.clone(),
            name: self.name.clone(),
        }
    }
}

impl fmt::Display for Object<'_> {
    /// Writes `<kind> <location>/<name>`, or `<kind> <name>` for a global object.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Object {
            collection,
            location,
            name,
            ..
        } = self;
        match location {
            Some(location) => write!(f, "{collection} {location}/{name}"),
            None => write!(f, "{collection} {name}"),
        }
    }
}

/// What a list of a project finds: the locket's objects and the undeclared, the objects Google
/// made, and those of a locket outside the chain.
#[derive(Debug, Default)]
pub(super) struct Found {
    /// The locket's objects and the undeclared.
    pub(super) listed: Vec<Listed>,
    /// A note of each object Google made.
    pub(super) notes: BTreeSet<Note>,
    /// Each object of a locket outside the chain, as `<kind> <location>/<name>`, with that
    /// locket's id.
    pub(super) foreign: Vec<(String, String)>,
}

impl Found {
    /// Returns what `found` holds, after what this holds.
    pub(super) fn and(mut self, found: Found) -> Found {
        self.listed.extend(found.listed);
        self.notes.extend(found.notes);
        self.foreign.extend(found.foreign);
        self
    }
}

impl Client<'_> {
    /// Sorts `object`, which is not one of the locket's own kinds, into `found`: one of the
    /// locket's or of its chain is left, another locket's is foreign, Google's is noted, and
    /// any other is listed undeclared.
    pub(super) fn sort(&self, object: Object<'_>, found: &mut Found) {
        match object.mark {
            Some(id) if id == self.locket.id || self.locket.chain.contains(id) => {}
            Some(id) => found.foreign.push((object.to_string(), id.to_owned())),
            None if object.google => {
                found.notes.insert(Note {
                    kind: None,
                    text: format!(
                        "project `{}` holds `{}`, made by Google",
                        self.project,
                        object.kind()
                    ),
                });
            }
            None => found.listed.push(Listed {
                kind: ResourceKind::GoogleCloud(object.kind()),
                id: object.name,
                fields: Fields::new(),
            }),
        }
    }

    /// Returns each disk of the project, of every zone.
    pub(super) async fn all_disks(&self) -> Call<Vec<Disk>> {
        let sdk = self.sdk().await?;
        let mut pages = sdk
            .disks
            .aggregated_list()
            .set_project(&self.project)
            .by_page();
        let mut disks = Vec::new();
        while let Some(page) = pages.next().await {
            for (scope, list) in called(page)?.items {
                for mut disk in list.disks {
                    disk.zone.get_or_insert_with(|| scope.clone());
                    disks.push(disk);
                }
            }
        }
        Ok(disks)
    }

    /// Returns each disk of `disks` no instance uses that is not the locket's.
    pub(super) fn disks(&self, disks: &[Disk]) -> Found {
        let mut found = Found::default();
        for disk in disks.iter().filter(|disk| disk.users.is_empty()) {
            let object = Object::new(
                Collection::Disk,
                disk.zone.as_deref(),
                disk.name.as_deref(),
                disk.description.as_deref(),
                &disk.labels,
            );
            self.sort(object, &mut found);
        }
        found
    }

    /// Returns each bucket of the project that is not a staging bucket of the locket's.
    pub(super) fn undeclared_buckets(&self, buckets: &[Bucket]) -> Found {
        let mut found = Found::default();
        for bucket in buckets {
            let labels: HashMap<String, String> = bucket.labels.clone().into_iter().collect();
            let mut object =
                Object::new(Collection::Bucket, None, Some(&bucket.name), None, &labels);
            object.mark = bucket.labels.get(mark::LABEL).map(String::as_str);
            self.sort(object, &mut found);
        }
        found
    }

    /// Deletes the object of `collection` named `name` at `location`, the locket's or undeclared;
    /// a bucket's objects, each of its versions, go first.
    pub(super) async fn remove(
        &self,
        collection: Collection,
        location: Option<&str>,
        name: &str,
    ) -> Call<()> {
        let sdk = self.sdk().await?;
        let project = &self.project;
        let located = || {
            location.ok_or_else(|| {
                Failure::Refused(format!("missing location of `{collection}` `{name}`"))
            })
        };
        match collection {
            Collection::Network => {
                let delete = sdk.networks.delete().set_project(project).set_network(name);
                self.done(delete.poller()).await
            }
            Collection::Subnetwork => {
                let delete = sdk
                    .subnetworks
                    .delete()
                    .set_project(project)
                    .set_region(located()?)
                    .set_subnetwork(name);
                self.done(delete.poller()).await
            }
            Collection::Address => {
                let delete = sdk
                    .addresses
                    .delete()
                    .set_project(project)
                    .set_region(located()?)
                    .set_address(name);
                self.done(delete.poller()).await
            }
            Collection::Firewall => {
                let delete = sdk
                    .firewalls
                    .delete()
                    .set_project(project)
                    .set_firewall(name);
                self.done(delete.poller()).await
            }
            Collection::Instance => {
                let delete = sdk
                    .instances
                    .delete()
                    .set_project(project)
                    .set_zone(located()?)
                    .set_instance(name);
                self.done(delete.poller()).await
            }
            Collection::ResourcePolicy => {
                let delete = sdk
                    .resource_policies
                    .delete()
                    .set_project(project)
                    .set_region(located()?)
                    .set_resource_policy(name);
                self.done(delete.poller()).await
            }
            Collection::Disk => {
                let delete = sdk
                    .disks
                    .delete()
                    .set_project(project)
                    .set_zone(located()?)
                    .set_disk(name);
                self.done(delete.poller()).await
            }
            Collection::Image => {
                let delete = sdk.images.delete().set_project(project).set_image(name);
                self.done(delete.poller()).await
            }
            Collection::Bucket => self.empty_and_delete(name).await,
        }
    }

    /// Deletes each version of each object of the bucket `name`, then the bucket.
    pub(super) async fn empty_and_delete(&self, name: &str) -> Call<()> {
        let query = [("versions", "true")];
        let request = self.http.get(self.url(&format!("storage/v1/b/{name}/o")));
        let request = self.authorized(request.query(&query)).await?;
        let (objects, _): (Vec<Stored>, _) = google::list::<Storage, _>(request).await?;
        for object in objects {
            let mut url = Url::parse(&self.url(&format!("storage/v1/b/{name}/o")))
                .map_err(|error| Failure::Refused(format!("invalid storage url: {error}")))?;
            url.path_segments_mut()
                .map_err(|()| Failure::Refused(String::from("invalid storage url")))?
                .push(&object.name);
            let request = self
                .http
                .delete(url)
                .query(&[("generation", object.generation)]);
            self.storage(request).await?;
        }
        let request = self.http.delete(self.url(&format!("storage/v1/b/{name}")));
        self.storage(request).await.map(drop)
    }
}

/// A bucket of the project, by its name, with its labels, location and soft delete policy.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct Bucket {
    /// Its name.
    pub(super) name: String,
    /// Its labels.
    #[serde(default)]
    pub(super) labels: BTreeMap<String, String>,
    /// Its location, as `US-CENTRAL1`.
    #[serde(default)]
    pub(super) location: String,
    /// Its soft delete policy.
    #[serde(default, rename = "softDeletePolicy")]
    pub(super) soft_delete: Option<SoftDelete>,
}

/// A bucket's soft delete policy: how long a deleted object stays restorable, in seconds as
/// text, `0` for none.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct SoftDelete {
    /// The retention.
    #[serde(rename = "retentionDurationSeconds")]
    pub(super) retention: String,
}

impl Answer for Bucket {}

/// One version of an object of a bucket.
#[derive(Debug, Deserialize)]
struct Stored {
    name: String,
    generation: String,
}

impl Answer for Stored {}
