//! The one provider: GCP over its REST API, authenticated with the
//! application default credentials. Content — the bucket, the tarball, the
//! image — is palm's and is created and deleted here; the network resources
//! and the instances are tofu's, rendered by [`render`] and applied against
//! state that lives for one apply. The image is inserted through the API
//! rather than declared, because `google_compute_image` states no
//! architecture and an instance boots only an image that names one.

pub mod policy;
pub mod render;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::blocking::{Client, Response};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::cloud::{
    self, Actual, BELMONT, CLUSTER, HOST, ImageSpec, ImageState, Instance, MANAGED_BY, Provider,
    Subnetwork,
};
use crate::manifest::Architecture;
use crate::resolve::Resolved;

/// This provider, as the lock's parsed placement names it.
pub const PROVIDER: protocol::lock::Provider = protocol::lock::Provider::Gcp;

const COMPUTE: &str = "https://compute.googleapis.com/compute/v1";
const STORAGE: &str = "https://storage.googleapis.com/storage/v1";
const UPLOAD: &str = "https://storage.googleapis.com/upload/storage/v1";
/// Where the image import reads an uploaded object from.
const OBJECTS: &str = "https://storage.googleapis.com";
const OAUTH: &str = "https://oauth2.googleapis.com/token";

/// The placement fields a gcp host declares — two required, one optional.
/// Unknown keys are refused: a typo that renders silently is a machine of the
/// wrong shape.
const MACHINE_TYPE: &str = "machine-type";
const ZONE: &str = "zone";
const DISK_GB: &str = "disk-gb";

/// The one per-scope warning that means a scope was read and holds nothing.
/// Every other warning means the scope was not read.
const EMPTY_SCOPE: &str = "NO_RESULTS_ON_PAGE";

/// A listing that has not terminated in this many pages is not going to.
const PAGES: usize = 1000;

/// How long to wait on one long-running operation. Importing a multi-gigabyte
/// raw disk is minutes of work.
const OPERATION: Duration = Duration::from_secs(30 * 60);

/// How often a resource is read back while an operation runs. `operations.wait`
/// blocks server-side and `settle` is a plain poll; both pace themselves by
/// this, because a wait the api answers at once is a poll too.
const POLL: Duration = Duration::from_secs(5);

/// How long any one api call may take. `operations.wait` blocks server-side
/// for up to two minutes by contract, so this is the ceiling that leaves it
/// room; the upload is the one request that carries gigabytes and names its
/// own below.
const REQUEST: Duration = Duration::from_secs(3 * 60);

/// How long the artifact upload may take: the whole disk in one request, over
/// whatever line the operator has.
const TRANSFER: Duration = Duration::from_secs(4 * 60 * 60);

/// How long a minted access token is used before another is minted. An apply
/// outlives its own credential — two thirty-minute operation waits and an
/// upload of gigabytes — so every request takes the token from one place and
/// that place re-mints on the way past. With `REQUEST` above, a token is at
/// most this old when a call starts and this plus `REQUEST` when it ends, both
/// well inside the hour the api gives one.
const TOKEN: Duration = Duration::from_secs(20 * 60);

/// Converge the cluster's gcp hosts: their images stored, their instances and
/// network reconciled, and whatever the lock no longer names deleted.
///
/// The plan is the lock's: every rendered field — the image, the disk, the
/// zone — is a committed resolution, so tofu plans a replacement exactly when
/// the lock changed and never because a rebuild left different bytes on the
/// operator's disk. Discovery supplies only what exists, which decides
/// imports and deletions and nothing else.
pub fn converge(resolved: &Resolved, images: Option<&Path>) -> Result<()> {
    let cluster = &resolved.lock.cluster;
    let hosts = cloud::hosts(resolved, PROVIDER, images)?;

    // The whole plan, from the lock alone and before the provider is opened:
    // a declaration that cannot be planned is refused with nothing created.
    let mut instances = Vec::new();
    for host in &hosts {
        let placed = placement(host.name, host.fields)?;
        instances.push(render::Instance {
            host: host.name.to_string(),
            zone: placed.zone,
            machine_type: placed.machine_type,
            image: host.image.name.clone(),
            // The disk cannot be smaller than what is written onto it.
            disk_gb: placed.disk_gb.max(host.image.size_gb),
        });
    }
    let region = region(&instances)?;

    let gcp = Gcp::open(cluster)?;

    // Actual, read whole and before anything is created. A listing taken
    // after a create can miss what was just created, and this one is what
    // deletion is computed from.
    let actual = gcp.discover()?;

    // The images first, then the network and the instances together in one
    // render and one apply. A cluster whose lock names no cloud host stores
    // nothing and renders nothing; the collection below is what takes its
    // network away.
    if let Some(region) = &region {
        for host in &hosts {
            cloud::store(&gcp, host, region, &actual)?;
        }
        let document = render::document(&render::Plan {
            project: &gcp.project,
            cluster,
            region,
            instances,
            actual: &actual,
        })?;
        cloud::tofu(&document)?;
    }

    // The delta's other half, always. Both sides come from the one read
    // above, so an incomplete answer defers a deletion rather than inventing
    // one, and the desired sets are exact names rather than patterns.
    let desired: BTreeSet<String> = hosts
        .iter()
        .map(|host| render::instance(cluster, host.name))
        .collect();
    for orphan in cloud::orphans(&actual.instances, &desired, |i: &Instance| i.name.as_str()) {
        println!("deleting instance {}", orphan.name);
        gcp.delete_instance(orphan)?;
    }
    collect_network(&gcp, cluster, region.as_deref(), &actual)?;

    let referenced: BTreeSet<String> = hosts.iter().map(|host| host.image.name.clone()).collect();
    let held: Vec<String> = actual.images.keys().cloned().collect();
    for orphan in cloud::orphans(&held, &referenced, |name: &String| name.as_str()) {
        println!("deleting image {orphan}");
        gcp.delete_image(orphan)?;
    }
    Ok(())
}

/// Take away every network resource the lock no longer names: all of them
/// when the last cloud host is dropped, and the subnetwork of a region the
/// cluster has moved out of. The order is the provider's dependency order —
/// the firewall and the subnetwork hold the network, and the instances above
/// hold the subnetwork.
fn collect_network(gcp: &Gcp, cluster: &str, region: Option<&str>, actual: &Actual) -> Result<()> {
    // The network is three names, so the delta over it is membership rather
    // than a set difference: a name is wanted when the lock places a region
    // and the name is the one this cluster's render gives that region.
    let wanted = |name: &str| {
        region.is_some_and(|region| {
            [
                render::network(cluster),
                render::subnetwork(cluster, region),
                render::firewall(cluster),
            ]
            .iter()
            .any(|desired| desired == name)
        })
    };

    let firewall = render::firewall(cluster);
    if actual.network.contains(&firewall) && !wanted(&firewall) {
        println!("deleting firewall {firewall}");
        gcp.delete_firewall(&firewall)?;
    }
    for held in &actual.subnetworks {
        if !wanted(&held.name) {
            println!("deleting subnetwork {} in {}", held.name, held.region);
            gcp.delete_subnetwork(held)?;
        }
    }
    let network = render::network(cluster);
    if actual.network.contains(&network) && !wanted(&network) {
        println!("deleting network {network}");
        gcp.delete_network(&network)?;
    }
    Ok(())
}

/// The one region the cluster's cloud hosts sit in — where the store, the
/// images and the subnetwork all live. `None` when the lock names no cloud
/// host, which is the cluster whose network is being taken away.
fn region(instances: &[render::Instance]) -> Result<Option<String>> {
    let mut regions = BTreeSet::new();
    for instance in instances {
        regions.insert(render::region(&instance.zone)?);
    }
    match regions.into_iter().collect::<Vec<_>>()[..] {
        [] => Ok(None),
        [region] => Ok(Some(region.to_string())),
        _ => bail!(
            "the lock zones this cluster's gcp hosts across several regions; multiple regions: \
             not implemented — declare every `zone` in one region in cluster.toml, then run \
             palm apply"
        ),
    }
}

/// A host's placement, as its table declares it.
#[derive(Debug)]
pub(crate) struct Placed {
    zone: String,
    machine_type: String,
    /// The boot disk's minimum size. Optional, because the minimum already gives way
    /// to the image's own size — so a required key here would ask every host
    /// to restate a number that is never a claim about what it gets.
    disk_gb: u64,
}

/// A gcp placement, read whole: every key this provider takes, the type it
/// takes each as, and nothing else. Pure, and the only reading — the
/// converge below plans from it and `check` validates through it, so a typo is
/// refused in CI rather than part-way through an apply.
pub(crate) fn placement(host: &str, declared: &BTreeMap<String, String>) -> Result<Placed> {
    let mut fields = declared.clone();
    let mut take = |key: &str| -> Result<String> {
        fields.remove(key).with_context(|| {
            format!(
                "host `{host}`: a gcp placement declares `{key}` — \
                 {{ cloud = \"gcp\", machine-type = \"e2-small\", zone = \"us-central1-a\" }}"
            )
        })
    };
    let zone = take(ZONE)?;
    let machine_type = take(MACHINE_TYPE)?;
    let disk_gb = match fields.remove(DISK_GB) {
        Some(declared) => declared.parse().with_context(|| {
            format!(
                "host `{host}`: `{DISK_GB} = \"{declared}\"`; the boot disk's minimum size is a whole \
                 number of gigabytes — write it as one, then run palm check"
            )
        })?,
        None => policy::DISK_GB,
    };
    if let Some(unknown) = fields.keys().next() {
        bail!(
            "host `{host}`: the gcp placement declares `{unknown}`; a gcp placement takes \
             `{MACHINE_TYPE}`, `{ZONE}` and optionally `{DISK_GB}` — drop the key, then run \
             palm check"
        );
    }
    // The region the store, the image and the subnetwork all derive from.
    render::region(&zone).with_context(|| format!("host `{host}`"))?;
    Ok(Placed {
        zone,
        machine_type,
        disk_gb,
    })
}

/// The project's hold on the provider: the credential every request is signed
/// with, and the names everything else derives from.
pub struct Gcp {
    http: Client,
    bearer: Bearer,
    project: String,
    cluster: String,
    bucket: String,
}

impl Gcp {
    pub fn open(cluster: &str) -> Result<Self> {
        let adc = Adc::read()?;
        let project = adc.project()?;
        let http = Client::builder()
            .timeout(REQUEST)
            .connect_timeout(Duration::from_secs(30))
            .build()
            .context("building the https client")?;
        let bearer = Bearer::open(adc, &http)?;
        Ok(Gcp {
            http,
            bearer,
            bucket: policy::bucket(render::PREFIX, cluster, &project)?,
            project,
            cluster: cluster.to_string(),
        })
    }

    /// The token this request carries, generated again when the held one has been
    /// held long enough that the api would refuse it.
    fn token(&self) -> Result<Zeroizing<String>> {
        self.bearer.token(&self.http)
    }

    fn get(&self, url: &str) -> Result<Value> {
        let sent = self
            .http
            .get(url)
            .bearer_auth(&*self.token()?)
            .send()
            .with_context(|| format!("GET {url}"))?;
        read(sent, url)
    }

    fn post(&self, url: &str, body: &Value) -> Result<Value> {
        let sent = self
            .http
            .post(url)
            .bearer_auth(&*self.token()?)
            .json(body)
            .send()
            .with_context(|| format!("POST {url}"))?;
        read(sent, url)
    }

    /// A delete that has already happened is a delete: reconciliation runs
    /// against a listing that may be a moment stale.
    fn delete(&self, url: &str) -> Result<Option<Value>> {
        let sent = self
            .http
            .delete(url)
            .bearer_auth(&*self.token()?)
            .send()
            .with_context(|| format!("DELETE {url}"))?;
        if sent.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        read(sent, url).map(Some)
    }

    /// Walk a paginated listing to its end, handing every page to `page`.
    fn walk(&self, url: &str, mut page: impl FnMut(&Value) -> Result<()>) -> Result<()> {
        let mut token: Option<String> = None;
        for _ in 0..PAGES {
            let separator = if url.contains('?') { '&' } else { '?' };
            let mut next = format!("{url}{separator}maxResults=500");
            if let Some(token) = &token {
                next.push_str("&pageToken=");
                next.push_str(token);
            }
            let body = self.get(&next)?;
            readable(&body, url)?;
            page(&body)?;
            match next_page(&body) {
                Some(more) => token = Some(more.to_string()),
                None => return Ok(()),
            }
        }
        bail!(
            "{url} returned more than {PAGES} pages; a listing terminates or discovery is \
             incomplete — retry palm apply"
        )
    }

    /// The one name in a flat listing that is exactly `wanted`, if it is
    /// there. The network resources carry no labels, so a name is all there
    /// is to go on — and it has to be the whole name: cluster names nest, so
    /// cluster `dev`'s prefix also reads cluster `dev-2`'s resources, and a
    /// prefix that licenses a delete is a cross-cluster delete waiting for a
    /// second cluster.
    fn exact(&self, url: &str, wanted: &str, into: &mut BTreeSet<String>) -> Result<()> {
        self.walk(url, |page| {
            for row in rows(page) {
                if row.get("name").and_then(Value::as_str) == Some(wanted) {
                    into.insert(wanted.to_string());
                }
            }
            Ok(())
        })
    }

    /// Wait for a long-running operation, at `scope` (`global`, or a zone).
    fn wait(&self, scope: &str, operation: &Value, what: &str) -> Result<()> {
        let name = operation
            .get("name")
            .and_then(Value::as_str)
            .with_context(|| format!("{what}: the api named no operation"))?
            .to_string();
        let url = format!(
            "{COMPUTE}/projects/{}/{scope}/operations/{name}/wait",
            self.project
        );
        let deadline = std::time::Instant::now() + OPERATION;
        let mut state = operation.clone();
        while !finished(&state, what)? {
            if std::time::Instant::now() > deadline {
                bail!(
                    "{what}: operation {name} is still running after {OPERATION:?}; the api \
                     gives no outcome — check it in the cloud console, then run palm apply again"
                );
            }
            let asked = std::time::Instant::now();
            state = self.post(&url, &json!({}))?;
            // `operations.wait` blocks server-side, and answering at once is
            // within its contract — so what the call did not spend waiting is
            // spent here, and a resource that finishes fast is polled at
            // `settle`'s pace rather than as fast as the wire allows.
            if !finished(&state, what)?
                && let Some(rest) = POLL.checked_sub(asked.elapsed())
            {
                std::thread::sleep(rest);
            }
        }
        Ok(())
    }

    fn object_url(&self, artifact: &str) -> String {
        format!("{STORAGE}/b/{}/o/{artifact}", self.bucket)
    }

    fn image_url(&self, name: &str) -> String {
        format!("{COMPUTE}/projects/{}/global/images/{name}", self.project)
    }

    /// Post the image, and say whether the name was already taken.
    fn insert_image(&self, spec: &ImageSpec<'_>) -> Result<Insert> {
        let url = format!("{COMPUTE}/projects/{}/global/images", self.project);
        let sent = self
            .http
            .post(&url)
            .bearer_auth(&*self.token()?)
            .json(&image_body(spec, &self.bucket, &self.cluster))
            .send()
            .with_context(|| format!("POST {url}"))?;
        if sent.status() == StatusCode::CONFLICT {
            return Ok(Insert::Taken);
        }
        let operation = read(sent, &url)?;
        self.wait("global", &operation, &format!("image {}", spec.name))?;
        Ok(Insert::Made)
    }

    /// Wait for the image `name` to reach a state that is an answer: `Ready`
    /// is an image an instance can be created from, `Failed` is a name
    /// occupied by nothing. An import runs for minutes, so a name that exists
    /// says nothing until this returns.
    fn settle(&self, name: &str) -> Result<ImageState> {
        let url = self.image_url(name);
        let deadline = std::time::Instant::now() + OPERATION;
        loop {
            match image_state(&self.get(&url)?) {
                ImageState::Pending => {}
                terminal => return Ok(terminal),
            }
            if std::time::Instant::now() > deadline {
                bail!(
                    "image {name} is still importing after {OPERATION:?}; an instance boots \
                     only a ready image — run palm apply again once the import lands"
                );
            }
            std::thread::sleep(POLL);
        }
    }
}

/// Whether a long-running operation is over, and its outcome: an operation
/// that finished carrying an error failed, and the error is the api's own
/// account of why.
fn finished(state: &Value, what: &str) -> Result<bool> {
    if state.get("status").and_then(Value::as_str) != Some("DONE") {
        return Ok(false);
    }
    match state.get("error") {
        Some(error) => bail!("{what}: {error}"),
        None => Ok(true),
    }
}

/// What posting an image found: a name free to take, or one already held.
#[derive(PartialEq, Eq)]
enum Insert {
    Made,
    Taken,
}

impl Provider for Gcp {
    fn ensure_store(&self, region: &str) -> Result<()> {
        let url = format!("{STORAGE}/b/{}", self.bucket);
        let found = self
            .http
            .get(&url)
            .bearer_auth(&*self.token()?)
            .send()
            .with_context(|| format!("GET {url}"))?;
        // The region a store was deleted from for being in the wrong one. The
        // create below can be refused for a name already held, and this is what
        // tells a store somebody else just made from the one this call thought
        // it had taken away.
        let mut vacated = None;
        if found.status() != StatusCode::NOT_FOUND {
            let held = read(found, &url)?;
            let location = held
                .get("location")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if location.eq_ignore_ascii_case(region) {
                return Ok(());
            }
            // A store in a region the cluster has left would send every
            // artifact through it, and it holds nothing to preserve: the
            // object's whole life is one call, so the store is empty between
            // applies by design.
            println!("the artifact store is in {location} and the cluster is in {region} — remade");
            self.delete(&url)?;
            vacated = Some(location);
        }
        let create = format!("{STORAGE}/b?project={}", self.project);
        let sent = self
            .http
            .post(&create)
            .bearer_auth(&*self.token()?)
            .json(&store_body(&self.bucket, region))
            .send()
            .with_context(|| format!("POST {create}"))?;
        if sent.status() == StatusCode::CONFLICT {
            // A name still taken after the store under it was deleted is that
            // store: a bucket name stays reserved for a moment after deletion,
            // and calling this success would send the artifact to the region
            // the cluster has left.
            if let Some(location) = vacated {
                bail!(
                    "the artifact store {} was deleted for being in {location} and the name is \
                     still held; a bucket name stays reserved for a short while after deletion \
                     — run palm apply again",
                    self.bucket
                );
            }
            return Ok(());
        }
        read(sent, &create).map(drop)
    }

    fn upload(&self, artifact: &str, path: &Path) -> Result<()> {
        let url = format!(
            "{UPLOAD}/b/{}/o?uploadType=media&name={artifact}",
            self.bucket
        );
        let file = File::open(path).with_context(|| format!("reading {}", path.display()))?;
        let sent = self
            .http
            .post(&url)
            .bearer_auth(&*self.token()?)
            .header("content-type", "application/gzip")
            // The one request that carries the artifact whole, and the one
            // that needs longer than an api call is given.
            .timeout(TRANSFER)
            .body(file)
            .send()
            .with_context(|| format!("uploading {}", path.display()))?;
        read(sent, &url).map(drop)
    }

    fn ensure_image(&self, spec: &ImageSpec<'_>) -> Result<()> {
        // The name is the content, so a name already taken is either the
        // image this call would have made or a name a failed import left
        // behind. Which one it is has to be waited for: the object below is
        // that import's only source, and dropping it out from under a
        // concurrent import would leave a name that can never become ready.
        if self.insert_image(spec)? == Insert::Taken
            && self.settle(spec.name)? == ImageState::Failed
        {
            println!("image {} failed to import — re-importing", spec.name);
            self.delete_image(spec.name)?;
            if self.insert_image(spec)? == Insert::Taken {
                bail!(
                    "image {} was taken again while it was being re-imported; another apply \
                     holds this name — wait for it to finish, then run palm apply again",
                    spec.name
                );
            }
        }
        // The object's whole life is this call, and the image is ready to be
        // the source of nothing further.
        self.delete(&self.object_url(spec.artifact)).map(drop)
    }

    fn discover(&self) -> Result<Actual> {
        let mut network = BTreeSet::new();
        self.exact(
            &format!("{COMPUTE}/projects/{}/global/networks", self.project),
            &render::network(&self.cluster),
            &mut network,
        )?;
        self.exact(
            &format!("{COMPUTE}/projects/{}/global/firewalls", self.project),
            &render::firewall(&self.cluster),
            &mut network,
        )?;

        // A subnetwork's name carries the region it sits in, and the region
        // comes back on the row — so the name this cluster would have given
        // a subnetwork *there* is computable, and the match stays exact even
        // for a region the lock has moved out of.
        let mut subnetworks = BTreeSet::new();
        self.walk(
            &format!("{COMPUTE}/projects/{}/aggregated/subnetworks", self.project),
            |page| {
                for row in scoped(page, "subnetworks")? {
                    let (Some(name), Some(region)) = (
                        row.get("name").and_then(Value::as_str),
                        row.get("region").and_then(Value::as_str),
                    ) else {
                        continue;
                    };
                    let region = last(region);
                    if name == render::subnetwork(&self.cluster, region) {
                        subnetworks.insert(Subnetwork {
                            name: name.to_string(),
                            region: region.to_string(),
                        });
                    }
                }
                Ok(())
            },
        )?;

        let mut instances = Vec::new();
        self.walk(
            &format!("{COMPUTE}/projects/{}/aggregated/instances", self.project),
            |page| {
                for row in scoped(page, "instances")? {
                    if !ours(row, &self.cluster) {
                        continue;
                    }
                    let (Some(name), Some(zone)) = (
                        row.get("name").and_then(Value::as_str),
                        row.get("zone").and_then(Value::as_str),
                    ) else {
                        bail!(
                            "an instance row carries no name or no zone; discovery needs both \
                             to reconcile — run palm apply again"
                        );
                    };
                    instances.push(Instance {
                        name: name.to_string(),
                        zone: last(zone).to_string(),
                    });
                }
                Ok(())
            },
        )?;

        // Every image the labels say is this cluster's, in whatever state it
        // is: the state decides what may boot from it, the label decides what
        // palm may delete, and a failed import is palm's to collect too.
        let mut images = BTreeMap::new();
        self.walk(
            &format!("{COMPUTE}/projects/{}/global/images", self.project),
            |page| {
                for row in rows(page) {
                    if let Some(name) = row.get("name").and_then(Value::as_str)
                        && ours(row, &self.cluster)
                    {
                        images.insert(name.to_string(), image_state(row));
                    }
                }
                Ok(())
            },
        )?;

        Ok(Actual {
            network,
            subnetworks,
            instances,
            images,
        })
    }

    fn delete_image(&self, name: &str) -> Result<()> {
        self.collect(
            &self.image_url(name),
            "global",
            &format!("deleting image {name}"),
        )
    }

    fn delete_instance(&self, instance: &Instance) -> Result<()> {
        self.collect(
            &format!(
                "{COMPUTE}/projects/{}/zones/{}/instances/{}",
                self.project, instance.zone, instance.name
            ),
            &format!("zones/{}", instance.zone),
            &format!("deleting instance {}", instance.name),
        )
    }

    fn delete_firewall(&self, name: &str) -> Result<()> {
        self.collect(
            &format!(
                "{COMPUTE}/projects/{}/global/firewalls/{name}",
                self.project
            ),
            "global",
            &format!("deleting firewall {name}"),
        )
    }

    fn delete_subnetwork(&self, subnetwork: &Subnetwork) -> Result<()> {
        self.collect(
            &format!(
                "{COMPUTE}/projects/{}/regions/{}/subnetworks/{}",
                self.project, subnetwork.region, subnetwork.name
            ),
            &format!("regions/{}", subnetwork.region),
            &format!("deleting subnetwork {}", subnetwork.name),
        )
    }

    fn delete_network(&self, name: &str) -> Result<()> {
        self.collect(
            &format!("{COMPUTE}/projects/{}/global/networks/{name}", self.project),
            "global",
            &format!("deleting network {name}"),
        )
    }
}

impl Gcp {
    /// Delete one resource and wait for it to be gone. Every collection has
    /// this shape — the delete may have already happened, and the operation
    /// it returns has to finish before whatever the resource was holding can
    /// be deleted in turn.
    fn collect(&self, url: &str, scope: &str, what: &str) -> Result<()> {
        match self.delete(url)? {
            Some(operation) => self.wait(scope, &operation, what),
            None => Ok(()),
        }
    }
}

/// The bucket the artifact store is created as: regional, in the cluster's
/// own region, so the operator's upload and the import's read never cross an
/// ocean. Every value in it is [`policy`]'s, with its reason.
fn store_body(bucket: &str, region: &str) -> Value {
    json!({
        "name": bucket,
        // A bucket's location is upper-case by convention and accepted either
        // way; the region is what palm already derived from the hosts' zones.
        "location": region.to_uppercase(),
        "storageClass": policy::STORAGE_CLASS,
        "iamConfiguration": { "uniformBucketLevelAccess": { "enabled": true } },
        "lifecycle": { "rule": [{
            "action": { "type": "Delete" },
            "condition": { "age": policy::LIFECYCLE_AGE_DAYS },
        }] },
        "softDeletePolicy": { "retentionDurationSeconds": policy::SOFT_DELETE_SECONDS },
    })
}

/// The image resource inserted from an uploaded artifact. Stored in the
/// cluster's own region, so an instance pulls its boot disk from where it
/// sits rather than from whichever multi-region the source happened to be in.
fn image_body(spec: &ImageSpec<'_>, bucket: &str, cluster: &str) -> Value {
    json!({
        "name": spec.name,
        "rawDisk": { "source": format!("{OBJECTS}/{bucket}/{}", spec.artifact) },
        "storageLocations": [spec.region],
        "guestOsFeatures": [{ "type": policy::UEFI_COMPATIBLE }],
        "architecture": architecture(spec.architecture),
        "labels": {
            MANAGED_BY: BELMONT,
            CLUSTER: cluster,
            HOST: spec.host,
        },
    })
}

/// What an image row says the image is. An unknown or absent status is
/// `Pending`: something is happening to this name, and the only safe reading
/// of a state palm does not know is that it is not one to boot from yet.
fn image_state(row: &Value) -> ImageState {
    match row.get("status").and_then(Value::as_str) {
        Some("READY") => ImageState::Ready,
        Some("FAILED") => ImageState::Failed,
        _ => ImageState::Pending,
    }
}

/// The name the image resource takes for an architecture.
fn architecture(architecture: Architecture) -> &'static str {
    match architecture {
        Architecture::X86_64 => "X86_64",
        Architecture::Aarch64 => "ARM64",
    }
}

/// The last segment of a resource url — how every scope comes back.
fn last(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

/// Whether a resource is this cluster's to reconcile. Both labels are
/// required: `managed-by` says palm may delete it, `cluster` says which lock
/// decides.
fn ours(row: &Value, cluster: &str) -> bool {
    let label = |key: &str| {
        row.get("labels")
            .and_then(|l| l.get(key))
            .and_then(Value::as_str)
    };
    label(MANAGED_BY) == Some(BELMONT) && label(CLUSTER) == Some(cluster)
}

/// The token that continues a listing, or `None` at its end. Termination is
/// an absent token and nothing else — a short page, or an empty one, is
/// ordinary in the middle of an answer.
fn next_page(page: &Value) -> Option<&str> {
    page.get("nextPageToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
}

/// The rows of a flat listing page.
fn rows(page: &Value) -> &[Value] {
    page.get("items")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// A scope the api could not reach makes the answer incomplete, and the
/// answer drives deletion — so it is an error, never a smaller reading of
/// what the cluster holds.
fn readable(page: &Value, what: &str) -> Result<()> {
    match page.get("unreachables").and_then(Value::as_array) {
        Some(unreachable) if !unreachable.is_empty() => {
            bail!(
                "{what}: {} scopes could not be reached; deletion is computed from a complete \
                 read — run palm apply again",
                unreachable.len()
            )
        }
        _ => Ok(()),
    }
}

/// The rows of an aggregated listing page. A scope carries a warning either
/// because it holds nothing on this page or because it could not be read; the
/// second is a failure, and the two are one field apart.
fn scoped<'a>(page: &'a Value, kind: &str) -> Result<Vec<&'a Value>> {
    let mut rows = Vec::new();
    let Some(items) = page.get("items").and_then(Value::as_object) else {
        return Ok(rows);
    };
    for (scope, body) in items {
        if let Some(warning) = body.get("warning") {
            let code = warning
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("no code");
            if code != EMPTY_SCOPE {
                let message = warning
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("no message");
                bail!("`{scope}` could not be listed: {code} — {message}");
            }
        }
        rows.extend(
            body.get(kind)
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice),
        );
    }
    Ok(rows)
}

/// A response's body, or the api's own account of why there is none.
fn read(response: Response, what: &str) -> Result<Value> {
    let status = response.status();
    let body = response
        .text()
        .with_context(|| format!("reading the answer to {what}"))?;
    if !status.is_success() {
        let message = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or(body);
        bail!("{what}: {status} — {message}");
    }
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&body).with_context(|| format!("the answer to {what} is not json"))
}

/// The credential every request is signed with. An access token lives about an
/// hour and an apply's own bounds are longer than that — two thirty-minute
/// operation waits and an upload of gigabytes — so the token is held here and
/// minted again once it is old. One place holds the refresh credential, and no
/// request carries a token past its life.
struct Bearer {
    adc: Adc,
    held: std::cell::RefCell<(Zeroizing<String>, std::time::Instant)>,
}

impl Bearer {
    fn open(adc: Adc, http: &Client) -> Result<Self> {
        let token = adc.token(http)?;
        Ok(Bearer {
            adc,
            held: std::cell::RefCell::new((token, std::time::Instant::now())),
        })
    }

    fn token(&self, http: &Client) -> Result<Zeroizing<String>> {
        let mut held = self.held.borrow_mut();
        if held.1.elapsed() >= TOKEN {
            *held = (self.adc.token(http)?, std::time::Instant::now());
        }
        Ok(Zeroizing::new(held.0.to_string()))
    }
}

/// Application default credentials, as this machine holds them: the operator's
/// own, written by `gcloud auth application-default login`.
struct Adc {
    path: std::path::PathBuf,
    value: Value,
}

impl Adc {
    fn read() -> Result<Self> {
        let path = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| {
                    std::path::PathBuf::from(home)
                        .join(".config/gcloud/application_default_credentials.json")
                })
            })
            .context("no HOME and no GOOGLE_APPLICATION_CREDENTIALS")?;
        let text = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "reading {} — `gcloud auth application-default login` writes it",
                path.display()
            )
        })?;
        let value = serde_json::from_str(&text)
            .with_context(|| format!("{} is not json", path.display()))?;
        Ok(Adc { path, value })
    }

    fn field(&self, key: &str) -> Result<&str> {
        self.value
            .get(key)
            .and_then(Value::as_str)
            .with_context(|| format!("{} names no `{key}`", self.path.display()))
    }

    /// The project everything is created under. Nothing in the cluster
    /// declaration names it: a project is an account boundary, not a fact
    /// about the cluster.
    fn project(&self) -> Result<String> {
        if let Some(project) = std::env::var_os("GOOGLE_CLOUD_PROJECT")
            && !project.is_empty()
        {
            return Ok(project.to_string_lossy().into_owned());
        }
        for key in ["quota_project_id", "project_id"] {
            if let Ok(project) = self.field(key) {
                return Ok(project.to_string());
            }
        }
        bail!(
            "no gcp project — set GOOGLE_CLOUD_PROJECT, or \
             `gcloud auth application-default set-quota-project <project>`"
        )
    }

    fn token(&self, http: &Client) -> Result<Zeroizing<String>> {
        let kind = self.field("type")?;
        if kind != "authorized_user" {
            bail!(
                "{}: `{kind}` credentials — palm reads the user credentials \
                 `gcloud auth application-default login` writes",
                self.path.display()
            );
        }
        let form = [
            ("client_id", self.field("client_id")?),
            ("client_secret", self.field("client_secret")?),
            ("refresh_token", self.field("refresh_token")?),
            ("grant_type", "refresh_token"),
        ];
        let sent = http
            .post(OAUTH)
            .form(&form)
            .send()
            .context("exchanging the refresh token")?;
        let body = read(sent, "the token exchange")?;
        let token = body
            .get("access_token")
            .and_then(Value::as_str)
            .context("the token exchange returned no access token")?;
        Ok(Zeroizing::new(token.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The one rule that decides whether a listing is finished. Everything
    /// else about a page — how full it is, whether it holds anything at all —
    /// says nothing.
    #[test]
    fn only_an_absent_token_ends_a_listing() {
        assert_eq!(next_page(&json!({ "items": [] })), None);
        assert_eq!(next_page(&json!({ "nextPageToken": "" })), None);
        assert_eq!(
            next_page(&json!({ "items": [], "nextPageToken": "more" })),
            Some("more"),
            "an empty page mid-answer is ordinary"
        );
        assert_eq!(
            next_page(&json!({ "items": [{ "name": "a" }], "nextPageToken": "more" })),
            Some("more"),
            "a short page mid-answer is ordinary"
        );
    }

    /// An operation is over when the api says so, and an error carried on a
    /// finished operation is what it failed with. Any other status is work
    /// still running — which is what the wait above paces itself against.
    #[test]
    fn only_a_done_operation_is_over_and_an_error_on_one_is_a_failure() {
        assert!(!finished(&json!({ "status": "RUNNING" }), "image i").unwrap());
        assert!(!finished(&json!({}), "image i").unwrap());
        assert!(finished(&json!({ "status": "DONE" }), "image i").unwrap());
        let err = finished(
            &json!({ "status": "DONE", "error": { "errors": [{ "code": "QUOTA" }] } }),
            "image i",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("image i"), "{err}");
        assert!(err.contains("QUOTA"), "{err}");
    }

    /// A scope's warning is either "nothing here" or "this was not read", and
    /// the second must never look like the first.
    #[test]
    fn a_scope_that_was_not_read_fails_the_listing() {
        let empty = json!({
            "items": {
                "zones/us-central1-a": {
                    "warning": { "code": EMPTY_SCOPE, "message": "There are no results" },
                },
                "zones/us-central1-b": { "instances": [{ "name": "belmont-dev-cloud-1" }] },
            },
        });
        let rows = scoped(&empty, "instances").unwrap();
        assert_eq!(rows.len(), 1);

        let unread = json!({
            "items": {
                "zones/us-central1-a": {
                    "warning": { "code": "UNREACHABLE", "message": "the scope is unreachable" },
                },
            },
        });
        let err = scoped(&unread, "instances").unwrap_err().to_string();
        assert!(err.contains("us-central1-a"), "{err}");
        assert!(err.contains("UNREACHABLE"), "{err}");
    }

    #[test]
    fn an_unreachable_scope_is_never_an_empty_reading() {
        assert!(readable(&json!({ "items": {} }), "instances").is_ok());
        assert!(readable(&json!({ "unreachables": [] }), "instances").is_ok());
        assert!(
            readable(
                &json!({ "unreachables": ["zones/us-central1-a"] }),
                "instances"
            )
            .is_err()
        );
    }

    /// Both labels, or the resource is somebody else's.
    #[test]
    fn only_this_clusters_resources_are_ours() {
        let labelled = |labels: Value| json!({ "name": "x", "labels": labels });
        assert!(ours(
            &labelled(json!({ "managed-by": "belmont", "cluster": "dev", "host": "cloud-1" })),
            "dev"
        ));
        assert!(!ours(
            &labelled(json!({ "managed-by": "belmont", "cluster": "prod" })),
            "dev"
        ));
        assert!(!ours(&labelled(json!({ "cluster": "dev" })), "dev"));
        assert!(!ours(&json!({ "name": "x" }), "dev"));
    }

    #[test]
    fn a_scope_url_names_its_scope() {
        assert_eq!(
            last("https://www.googleapis.com/compute/v1/projects/p/zones/us-central1-a"),
            "us-central1-a"
        );
    }

    /// The name existing says nothing: only READY is an image an instance can
    /// be created from, FAILED is a name occupied by nothing, and anything
    /// else — PENDING, DELETING, a status this code has never seen — is
    /// something still happening.
    #[test]
    fn only_a_ready_image_is_one_to_boot_from() {
        let status = |s: &str| image_state(&json!({ "name": "i", "status": s }));
        assert_eq!(status("READY"), ImageState::Ready);
        assert_eq!(status("FAILED"), ImageState::Failed);
        assert_eq!(status("PENDING"), ImageState::Pending);
        assert_eq!(status("DELETING"), ImageState::Pending);
        assert_eq!(image_state(&json!({ "name": "i" })), ImageState::Pending);
    }

    /// The store's whole posture, held against the fields it is made of. Soft
    /// delete is the one that costs money when it is missing: a bucket
    /// inherits seven days of it, and soft-deleted bytes are billed for the
    /// whole window.
    #[test]
    fn the_store_is_regional_and_keeps_nothing_it_deletes() {
        let body = store_body("belmont-dev-p", "australia-southeast1");
        assert_eq!(body["name"], "belmont-dev-p");
        assert_eq!(body["location"], "AUSTRALIA-SOUTHEAST1");
        assert_eq!(body["storageClass"], policy::STORAGE_CLASS);
        assert_eq!(body["softDeletePolicy"]["retentionDurationSeconds"], "0");
        assert_eq!(body["lifecycle"]["rule"][0]["condition"]["age"], 1);
        assert_eq!(
            body["iamConfiguration"]["uniformBucketLevelAccess"]["enabled"],
            true
        );
    }

    /// The image lands in the cluster's own region, so the bytes an operator
    /// uploaded near their hosts are read back near them too.
    #[test]
    fn the_image_is_stored_in_the_clusters_region() {
        let body = image_body(
            &ImageSpec {
                name: "belmont-dev-cloud-1-9f86d081884c7d65",
                artifact: "belmont-dev-cloud-1-9f86d081884c7d65.tar.gz",
                architecture: Architecture::X86_64,
                host: "cloud-1",
                region: "australia-southeast1",
            },
            "belmont-dev-p",
            "dev",
        );
        assert_eq!(body["storageLocations"], json!(["australia-southeast1"]));
        assert_eq!(body["architecture"], "X86_64");
        assert_eq!(body["guestOsFeatures"][0]["type"], "UEFI_COMPATIBLE");
        assert_eq!(
            body["rawDisk"]["source"],
            "https://storage.googleapis.com/belmont-dev-p/\
             belmont-dev-cloud-1-9f86d081884c7d65.tar.gz"
        );
        assert_eq!(
            body["labels"],
            json!({ "managed-by": "belmont", "cluster": "dev", "host": "cloud-1" })
        );
    }

    /// The plan's disk: the placement's minimum, raised to the image when the
    /// image is bigger, and an unknown key refused by name.
    #[test]
    fn the_boot_disk_floor_is_declared_and_optional() {
        let placed = |fields: &[(&str, &str)]| {
            let fields: BTreeMap<String, String> = fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            placement("cloud-1", &fields)
        };
        let base = [("machine-type", "e2-small"), ("zone", "us-central1-a")];

        assert_eq!(placed(&base).unwrap().disk_gb, policy::DISK_GB);
        assert_eq!(
            placed(&[base[0], base[1], ("disk-gb", "100")])
                .unwrap()
                .disk_gb,
            100
        );

        let err = placed(&[base[0], base[1], ("disk-gb", "big")])
            .unwrap_err()
            .to_string();
        assert!(err.contains("whole number of gigabytes"), "{err}");

        let err = placed(&[base[0], base[1], ("disk-type", "pd-ssd")])
            .unwrap_err()
            .to_string();
        assert!(err.contains("disk-type"), "{err}");
    }

    /// One region, derived from the hosts' zones — and a cluster with no
    /// cloud host has none, which is the render that collects the network.
    #[test]
    fn the_region_is_the_one_the_hosts_place() {
        let instance = |zone: &str| render::Instance {
            host: "cloud-1".into(),
            zone: zone.into(),
            machine_type: "e2-small".into(),
            image: "belmont-dev-cloud-1-abc".into(),
            disk_gb: 20,
        };
        assert_eq!(region(&[]).unwrap(), None);
        assert_eq!(
            region(&[instance("us-central1-a"), instance("us-central1-c")]).unwrap(),
            Some("us-central1".to_string())
        );
        assert!(
            region(&[
                instance("us-central1-a"),
                instance("australia-southeast1-b")
            ])
            .is_err()
        );
    }
}
