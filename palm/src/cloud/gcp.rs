//! The one provider: GCP over its REST API, authenticated with the
//! application default credentials. Content — the bucket, the tarball, the
//! image — is palm's and is created and deleted here; the network plane and
//! the instances are tofu's, rendered by [`render`] and applied against a
//! state that lives for one ceremony.
//!
//! The image resource is inserted directly rather than declared, because the
//! provider's `google_compute_image` cannot state an architecture — and an
//! image that does not say what it runs on is one no instance will boot.

pub mod render;

use std::collections::BTreeSet;
use std::fs::File;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::blocking::{Client, Response};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::cloud::{
    self, Actual, BELMONT, CLUSTER, CloudHost, HOST, ImageSpec, Instance, MANAGED_BY, Provider,
};
use crate::manifest::Architecture;
use crate::resolve::Resolved;

/// The word a placement's `cloud` key carries for this provider.
pub const PROVIDER: &str = "gcp";

const COMPUTE: &str = "https://compute.googleapis.com/compute/v1";
const STORAGE: &str = "https://storage.googleapis.com/storage/v1";
const UPLOAD: &str = "https://storage.googleapis.com/upload/storage/v1";
/// Where the image import reads an uploaded object from.
const OBJECTS: &str = "https://storage.googleapis.com";
const OAUTH: &str = "https://oauth2.googleapis.com/token";

/// The placement fields a gcp host declares. Unknown keys are refused: a
/// typo that renders silently is a machine of the wrong shape.
const MACHINE_TYPE: &str = "machine-type";
const ZONE: &str = "zone";

/// The boot disk, in gigabytes. The pool is the last partition and grows into
/// whatever disk the machine turns out to have, so this is the room the nix
/// store gets.
const DISK_GB: u64 = 20;

/// The one per-scope warning that means a scope was read and holds nothing.
/// Every other warning means the scope was not read.
const EMPTY_SCOPE: &str = "NO_RESULTS_ON_PAGE";

/// A listing that has not terminated in this many pages is not going to.
const PAGES: usize = 1000;

/// How long to wait on one long-running operation. Importing a multi-gigabyte
/// raw disk is minutes of work.
const OPERATION: Duration = Duration::from_secs(30 * 60);

/// Converge the cluster's gcp hosts: their images stored, their instances
/// reconciled, and whatever the lock no longer names deleted.
pub fn converge(resolved: &Resolved, images: &Path) -> Result<()> {
    let cluster = &resolved.lock.cluster;
    let hosts = cloud::hosts(resolved, PROVIDER, images)?;
    let gcp = Gcp::open(cluster)?;

    // Actual, read whole and before anything is created. A listing taken
    // after a create can miss what was just created, and this one is what
    // deletion is computed from.
    let actual = gcp.discover()?;

    let mut instances = Vec::new();
    for host in &hosts {
        let (zone, machine_type) = placement(host)?;
        let size = cloud::store(&gcp, host, &actual)?;
        instances.push(render::Instance {
            host: host.name.to_string(),
            zone,
            machine_type,
            image: host.image.clone(),
            disk_gb: DISK_GB.max(size.div_ceil(1 << 30)),
        });
    }

    if !instances.is_empty() {
        let mut regions = BTreeSet::new();
        for instance in &instances {
            regions.insert(render::region(&instance.zone)?);
        }
        let [region] = regions.into_iter().collect::<Vec<_>>()[..] else {
            bail!("cloud hosts across more than one region: not implemented");
        };
        let region = region.to_string();
        let document = render::document(&render::Plan {
            project: &gcp.project,
            cluster,
            region: &region,
            instances,
            held: &actual.network,
        })?;
        cloud::tofu(&document)?;
    }

    // The delta's other half. Both sets come from the one read above, so an
    // incomplete answer defers a deletion rather than inventing one.
    let desired: BTreeSet<String> = hosts
        .iter()
        .map(|host| render::instance(cluster, host.name))
        .collect();
    for orphan in cloud::orphans(&actual.instances, &desired, |i: &Instance| i.name.as_str()) {
        println!("deleting instance {}", orphan.name);
        gcp.delete_instance(orphan)?;
    }

    let referenced: BTreeSet<String> = hosts.iter().map(|host| host.image.clone()).collect();
    let held: Vec<String> = actual.images.iter().cloned().collect();
    for orphan in cloud::orphans(&held, &referenced, |name: &String| name.as_str()) {
        println!("deleting image {orphan}");
        gcp.delete_image(orphan)?;
    }
    Ok(())
}

/// A host's zone and machine type, as its placement declares them.
fn placement(host: &CloudHost<'_>) -> Result<(String, String)> {
    let mut fields = host.fields.clone();
    let mut take = |key: &str| -> Result<String> {
        fields.remove(key).with_context(|| {
            format!(
                "host `{}`: a gcp placement declares `{key}` — \
                 {{ cloud = \"gcp\", machine-type = \"e2-small\", zone = \"us-central1-a\" }}",
                host.name
            )
        })
    };
    let zone = take(ZONE)?;
    let machine_type = take(MACHINE_TYPE)?;
    if let Some(unknown) = fields.keys().next() {
        bail!(
            "host `{}`: a gcp placement declares `{MACHINE_TYPE}` and `{ZONE}`, not `{unknown}`",
            host.name
        );
    }
    Ok((zone, machine_type))
}

/// The project's hold on the provider: one token for the ceremony, and the
/// names everything else derives from.
pub struct Gcp {
    http: Client,
    token: Zeroizing<String>,
    project: String,
    cluster: String,
    bucket: String,
}

impl Gcp {
    pub fn open(cluster: &str) -> Result<Self> {
        let adc = Adc::read()?;
        let project = adc.project()?;
        let http = Client::builder()
            // An artifact is gigabytes and an upload is one request: the
            // ceremony's own operation waits are what bound it.
            .timeout(None)
            .connect_timeout(Duration::from_secs(30))
            .build()
            .context("building the https client")?;
        let token = adc.token(&http)?;
        Ok(Gcp {
            http,
            token,
            bucket: bucket(cluster, &project)?,
            project,
            cluster: cluster.to_string(),
        })
    }

    fn get(&self, url: &str) -> Result<Value> {
        let sent = self
            .http
            .get(url)
            .bearer_auth(&*self.token)
            .send()
            .with_context(|| format!("GET {url}"))?;
        read(sent, url)
    }

    fn post(&self, url: &str, body: &Value) -> Result<Value> {
        let sent = self
            .http
            .post(url)
            .bearer_auth(&*self.token)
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
            .bearer_auth(&*self.token)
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
        bail!("{url} did not terminate in {PAGES} pages")
    }

    /// Every name in a flat listing that palm could have created.
    fn named(&self, url: &str, into: &mut BTreeSet<String>) -> Result<()> {
        self.walk(url, |page| {
            for row in rows(page) {
                if let Some(name) = row.get("name").and_then(Value::as_str)
                    && name.starts_with(render::PREFIX)
                {
                    into.insert(name.to_string());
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
        loop {
            if state.get("status").and_then(Value::as_str) == Some("DONE") {
                if let Some(error) = state.get("error") {
                    bail!("{what}: {error}");
                }
                return Ok(());
            }
            if std::time::Instant::now() > deadline {
                bail!("{what}: operation {name} is still running after {OPERATION:?}");
            }
            state = self.post(&url, &json!({}))?;
        }
    }

    fn object_url(&self, artifact: &str) -> String {
        format!("{STORAGE}/b/{}/o/{artifact}", self.bucket)
    }
}

impl Provider for Gcp {
    fn ensure_store(&self) -> Result<()> {
        let url = format!("{STORAGE}/b/{}", self.bucket);
        let found = self
            .http
            .get(&url)
            .bearer_auth(&*self.token)
            .send()
            .with_context(|| format!("GET {url}"))?;
        if found.status() != StatusCode::NOT_FOUND {
            read(found, &url)?;
            return Ok(());
        }
        let create = format!("{STORAGE}/b?project={}", self.project);
        let body = json!({
            "name": self.bucket,
            "location": "US",
            "storageClass": "STANDARD",
            "iamConfiguration": { "uniformBucketLevelAccess": { "enabled": true } },
            // An artifact outlives the image it becomes only when a ceremony
            // dies between the two; the store empties itself either way.
            "lifecycle": { "rule": [{ "action": { "type": "Delete" }, "condition": { "age": 1 } }] },
        });
        let sent = self
            .http
            .post(&create)
            .bearer_auth(&*self.token)
            .json(&body)
            .send()
            .with_context(|| format!("POST {create}"))?;
        if sent.status() == StatusCode::CONFLICT {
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
            .bearer_auth(&*self.token)
            .header("content-type", "application/gzip")
            .body(file)
            .send()
            .with_context(|| format!("uploading {}", path.display()))?;
        read(sent, &url).map(drop)
    }

    fn ensure_image(&self, spec: &ImageSpec<'_>) -> Result<()> {
        let url = format!("{COMPUTE}/projects/{}/global/images", self.project);
        let body = json!({
            "name": spec.name,
            "rawDisk": { "source": format!("{OBJECTS}/{}/{}", self.bucket, spec.artifact) },
            // The disk boots through systemd-stub, which is UEFI and nothing
            // else. SECURE_BOOT is never claimed: the UKI is unsigned.
            "guestOsFeatures": [{ "type": "UEFI_COMPATIBLE" }],
            "architecture": architecture(spec.architecture),
            "labels": {
                MANAGED_BY: BELMONT,
                CLUSTER: self.cluster.as_str(),
                HOST: spec.host,
            },
        });
        let sent = self
            .http
            .post(&url)
            .bearer_auth(&*self.token)
            .json(&body)
            .send()
            .with_context(|| format!("POST {url}"))?;
        // The name is the content: an image already under it is the image
        // this call would have made.
        if sent.status() != StatusCode::CONFLICT {
            let operation = read(sent, &url)?;
            self.wait("global", &operation, &format!("image {}", spec.name))?;
        }
        // The object's whole life is this call.
        self.delete(&self.object_url(spec.artifact)).map(drop)
    }

    fn discover(&self) -> Result<Actual> {
        let mut network = BTreeSet::new();
        self.named(
            &format!("{COMPUTE}/projects/{}/global/networks", self.project),
            &mut network,
        )?;
        self.named(
            &format!("{COMPUTE}/projects/{}/global/firewalls", self.project),
            &mut network,
        )?;
        self.walk(
            &format!("{COMPUTE}/projects/{}/aggregated/subnetworks", self.project),
            |page| {
                for row in scoped(page, "subnetworks")? {
                    if let Some(name) = row.get("name").and_then(Value::as_str)
                        && name.starts_with(render::PREFIX)
                    {
                        network.insert(name.to_string());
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
                        bail!("an instance came back without a name or a zone");
                    };
                    instances.push(Instance {
                        name: name.to_string(),
                        zone: last(zone).to_string(),
                    });
                }
                Ok(())
            },
        )?;

        let mut images = BTreeSet::new();
        self.walk(
            &format!("{COMPUTE}/projects/{}/global/images", self.project),
            |page| {
                for row in rows(page) {
                    if let Some(name) = row.get("name").and_then(Value::as_str)
                        && ours(row, &self.cluster)
                    {
                        images.insert(name.to_string());
                    }
                }
                Ok(())
            },
        )?;

        Ok(Actual {
            network,
            instances,
            images,
        })
    }

    fn delete_image(&self, name: &str) -> Result<()> {
        let url = format!("{COMPUTE}/projects/{}/global/images/{name}", self.project);
        match self.delete(&url)? {
            Some(operation) => self.wait("global", &operation, &format!("deleting image {name}")),
            None => Ok(()),
        }
    }

    fn delete_instance(&self, instance: &Instance) -> Result<()> {
        let url = format!(
            "{COMPUTE}/projects/{}/zones/{}/instances/{}",
            self.project, instance.zone, instance.name
        );
        match self.delete(&url)? {
            Some(operation) => self.wait(
                &format!("zones/{}", instance.zone),
                &operation,
                &format!("deleting instance {}", instance.name),
            ),
            None => Ok(()),
        }
    }
}

/// The store's name. Buckets are global, so the project is part of it.
fn bucket(cluster: &str, project: &str) -> Result<String> {
    let name = format!("{}-{cluster}-{project}", render::PREFIX);
    if name.len() > 63 {
        bail!("the artifact store would be named `{name}`, past the 63 characters a bucket has");
    }
    Ok(name)
}

/// The word the image resource takes for an architecture.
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
/// answer drives deletion — so it is an error, never an emptier world.
fn readable(page: &Value, what: &str) -> Result<()> {
    match page.get("unreachables").and_then(Value::as_array) {
        Some(unreachable) if !unreachable.is_empty() => {
            bail!("{what}: {} scopes could not be reached", unreachable.len())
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
    fn an_unreachable_scope_is_never_an_empty_world() {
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

    #[test]
    fn the_store_is_named_for_its_cluster_and_project() {
        assert_eq!(
            bucket("dev", "nodal-cogency-503823-d1").unwrap(),
            "belmont-dev-nodal-cogency-503823-d1"
        );
        assert!(bucket("dev", &"p".repeat(60)).is_err());
    }
}
