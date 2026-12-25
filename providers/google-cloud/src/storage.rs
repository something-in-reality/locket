//! The locket's bucket in Cloud Storage, and the workload identity pool through which its hosts reach it.
//!
//! No host has a key of Google's: it exchanges a token that its own kernel signs. The pool has a provider for
//! each host, which admits the components of that host alone, by the key of its kernel. Each folder of the
//! bucket is a managed folder, whose policy names the one component that has it. Google keeps a deleted pool
//! or provider for 30 days, and makes no other of its id meanwhile, so one that is needed again is undeleted.

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use controller::{Change, Found, Resources};
use futures::future::try_join_all;
use http::{Method, StatusCode};
use locket::schema::{Name, declaration};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use provider::http::json;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::State;
use crate::client::{Client, IAM, STORAGE};
use crate::error::{Error, Result};
use crate::machine::{HOST, LOCKET, Locket, Making};
use crate::wire::{self, Longrunning};

/// The role that a component has on its folder.
const ROLE: &str = "roles/storage.objectUser";

/// How long a deleted object is kept.
const KEPT: u64 = 30 * 24 * 60 * 60;

/// The days after which an upload that did not end is deleted.
const UNFINISHED: u64 = 1;

/// What the id of the provider of a host begins with.
const PROVIDER: &str = "host-";

/// The most characters of the id of a provider.
const LONGEST: usize = 32;

/// What the locket loses with the bucket.
const LOST: &str = "the locket's use of what is in it";

const POOL: &str = "pool ";
const BUCKET: &str = "bucket ";
const ACCESS: &str = "access ";
const FOLDER: &str = "folder ";

/// The settings of the bucket, of `account.nix`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Settings {
    /// A region or a multi-region, as Cloud Storage names it.
    location: String,
    /// `STANDARD` if there is none.
    storage_class: Option<String>,
    /// The project's number, by which IAM names it.
    number: u64,
    /// The id of the pool.
    pool: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) name: String,
    pub(crate) bucket: declaration::Bucket<Settings>,
}

/// Whose the bucket is, by its label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum Owner {
    #[serde(rename = "this locket")]
    Locket,
    #[serde(rename = "somebody else")]
    Other,
    #[serde(rename = "nobody (delete it to end its cost and the hosts' access to it)")]
    Nobody,
}

/// Where and how Cloud Storage keeps the bucket, its location and class in upper case as it writes both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Stored {
    owner: Owner,
    location: String,
    storage_class: String,
    /// How long a deleted object is kept, in seconds.
    kept: u64,
    /// The days after which an upload that did not end is deleted.
    unfinished: Option<u64>,
}

impl From<&Settings> for Stored {
    fn from(settings: &Settings) -> Stored {
        let class = settings.storage_class.as_deref().unwrap_or("STANDARD");
        Stored {
            owner: Owner::Locket,
            location: settings.location.to_ascii_uppercase(),
            storage_class: class.to_ascii_uppercase(),
            kept: KEPT,
            unfinished: Some(UNFINISHED),
        }
    }
}

impl Stored {
    fn read(bucket: &wire::Bucket, owner: Owner) -> Stored {
        let kept = bucket.soft_delete_policy["retentionDurationSeconds"].as_str();
        let rules = bucket.lifecycle["rule"].as_array();
        let ends = |rule: &&Value| rule["action"]["type"] == "AbortIncompleteMultipartUpload";
        let ends = rules.and_then(|rules| rules.iter().find(ends));
        Stored {
            owner,
            location: bucket.location.to_ascii_uppercase(),
            storage_class: bucket.storage_class.to_ascii_uppercase(),
            kept: kept.and_then(|kept| kept.parse().ok()).unwrap_or(0),
            unfinished: ends.and_then(|rule| rule["condition"]["age"].as_u64()),
        }
    }

    /// Returns what of a bucket may change, as Cloud Storage writes it.
    fn body(&self) -> Value {
        json!({
            "storageClass": self.storage_class,
            "softDeletePolicy": { "retentionDurationSeconds": self.kept.to_string() },
            "lifecycle": { "rule": [{
                "action": { "type": "AbortIncompleteMultipartUpload" },
                "condition": { "age": self.unfinished },
            }] },
        })
    }
}

/// Whose tokens the provider of a host admits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Access {
    issuer: String,
    /// The JWK of the key that signs them.
    key: String,
    /// The condition that they meet, in the Common Expression Language.
    condition: String,
}

/// What a folder of the bucket has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Folder {
    /// The components of the locket that have [`ROLE`] on it.
    components: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    MakePool(String),
    MakeBucket {
        bucket: String,
        stored: Stored,
    },
    /// Sets all but the location.
    SetBucket {
        bucket: String,
        stored: Stored,
    },
    /// Takes the locket's label off the bucket, which stays as it is, once the locket has the bucket `next`.
    Release {
        bucket: String,
        next: Option<String>,
    },
    /// Makes the provider of `host` admit `access` alone.
    Admit {
        pool: String,
        host: String,
        access: Access,
    },
    /// Deletes the provider of `host`.
    Dismiss {
        pool: String,
        host: String,
    },
    MakeFolder {
        bucket: String,
        folder: String,
    },
    /// Gives [`ROLE`] on the folder to `components`, and to no other component of the locket.
    Grant {
        bucket: String,
        folder: String,
        settings: Settings,
        components: BTreeSet<String>,
    },
}

/// Returns the changes that turn `found` into the bucket `wanted`. In a pool or a bucket that is somebody
/// else's nothing is made. No bucket is ever deleted, and no pool, through which the hosts reach it: a bucket
/// that is no longer wanted is nobody's.
pub(crate) fn plan(wanted: Option<&Wanted>, found: &Resources<State>) -> Vec<Change<State, Step>> {
    let mut changes = Vec::new();
    if let Some(Wanted { name, bucket }) = wanted {
        let pool = &bucket.settings.pool;
        let resources = [format!("{POOL}{pool}"), format!("{BUCKET}{name}")];
        let theirs = |resource| found.get(resource).is_some_and(|found| !found.ours);
        let theirs = resources.iter().any(theirs);
        let [pooled, stored] = resources;
        if !found.get(&pooled).is_some_and(|found| found.ours) {
            let steps = vec![Step::MakePool(pool.clone())];
            changes.push(Change::to(pooled, State::Pool {}, steps));
        }
        changes.extend(store(stored, name, &Stored::from(&bucket.settings), found));
        if !theirs {
            changes.extend(admit(bucket, found));
            changes.extend(grant(name, bucket, found));
        }
    }
    for (resource, found) in found {
        if let (State::Bucket(stored), Some(bucket)) = (&found.state, resource.strip_prefix(BUCKET))
            && stored.owner != Owner::Nobody
            && wanted.is_none_or(|wanted| wanted.name != bucket)
        {
            let release = Step::Release {
                bucket: bucket.to_owned(),
                next: wanted.map(|wanted| wanted.name.clone()),
            };
            let stored = Stored {
                owner: Owner::Nobody,
                ..stored.clone()
            };
            changes.push(Change::to(resource, State::Bucket(stored), vec![release]).losing(LOST));
        }
    }
    changes
}

/// Returns the change that keeps `bucket`, the resource `resource`, as `wanted`.
fn store(
    resource: String,
    bucket: &str,
    wanted: &Stored,
    found: &Resources<State>,
) -> Option<Change<State, Step>> {
    let (bucket, stored) = (bucket.to_owned(), wanted.clone());
    let change = |steps| Change::to(&resource, State::Bucket(wanted.clone()), steps);
    match found.get(&resource).map(|found| &found.state) {
        Some(State::Bucket(has)) if has == wanted => None,
        Some(State::Bucket(has)) if has.location != wanted.location => {
            let why = format!("a bucket cannot leave its location, {}", has.location);
            Some(change(Vec::new()).refused(why))
        }
        Some(_) => Some(change(vec![Step::SetBucket { bucket, stored }])),
        None => Some(change(vec![Step::MakeBucket { bucket, stored }])),
    }
}

/// Returns the changes by which the pool admits the components of each host of `wanted`, and of no other.
fn admit(
    wanted: &declaration::Bucket<Settings>,
    found: &Resources<State>,
) -> Vec<Change<State, Step>> {
    let pool = &wanted.settings.pool;
    let mut changes = Vec::new();
    for (host, key) in &wanted.hosts {
        let access = Access {
            issuer: wanted.issuer.clone(),
            key: key.clone(),
            condition: admits(host, wanted.folders.values()),
        };
        let (resource, state) = (format!("{ACCESS}{host}"), State::Access(access.clone()));
        if found.get(&resource).map(|found| &found.state) == Some(&state) {
            continue;
        }
        let (pool, host) = (pool.clone(), host.to_string());
        let long = PROVIDER.len() + host.len() > LONGEST;
        let change = Change::to(resource, state, vec![Step::Admit { pool, host, access }]);
        changes.push(match long {
            true => change
                .refused("Google's name for it is too long: a host's has 27 characters at most"),
            false => change,
        });
    }
    for (resource, found) in found {
        if let (State::Access(_), Some(host)) = (&found.state, resource.strip_prefix(ACCESS))
            && !wanted.hosts.keys().any(|wanted| wanted.as_str() == host)
        {
            let (pool, host) = (pool.clone(), host.to_owned());
            changes.push(Change::delete(resource, vec![Step::Dismiss { pool, host }]));
        }
    }
    changes
}

/// Returns the condition that a token of `host` meets where it is one of `components`.
fn admits<'a>(host: &Name, components: impl Iterator<Item = &'a String>) -> String {
    let at = format!("@{host}");
    let own = components.filter(|component| component.ends_with(&at));
    let own: BTreeSet<String> = own.map(|component| format!("'{component}'")).collect();
    let own: Vec<String> = own.into_iter().collect();
    format!("assertion.sub in [{}]", own.join(", "))
}

/// Returns the changes by which each folder of `bucket` is the one component's that `wanted` says, and any other
/// folder no component's.
fn grant(
    bucket: &str,
    wanted: &declaration::Bucket<Settings>,
    found: &Resources<State>,
) -> Vec<Change<State, Step>> {
    let folders = found
        .iter()
        .filter_map(|(resource, found)| match &found.state {
            State::Folder(has) => Some((resource.strip_prefix(FOLDER)?, has)),
            _ => None,
        });
    let has: BTreeMap<&str, &Folder> = folders.collect();
    let named = wanted.folders.keys().map(String::as_str);
    let named: BTreeSet<&str> = named.chain(has.keys().copied()).collect();
    let changes = named.into_iter().filter_map(|folder| {
        let components = wanted.folders.get(folder).cloned().into_iter().collect();
        let to = Folder { components };
        let has = has.get(folder);
        if has == Some(&&to) {
            return None;
        }
        let (bucket, folder) = (bucket.to_owned(), folder.to_owned());
        let grant = Step::Grant {
            bucket: bucket.clone(),
            folder: folder.clone(),
            settings: wanted.settings.clone(),
            components: to.components.clone(),
        };
        let resource = format!("{FOLDER}{folder}");
        let make = has.is_none().then_some(Step::MakeFolder { bucket, folder });
        let steps = make.into_iter().chain([grant]).collect();
        Some(Change::to(resource, State::Folder(to), steps))
    });
    changes.collect()
}

/// Returns what the name of each component as a principal of the pool begins with.
fn principals(Settings { number, pool, .. }: &Settings) -> String {
    format!(
        "principal://iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{pool}/subject/"
    )
}

fn whose(ours: bool, state: State) -> Found<State> {
    match ours {
        true => Found::ours(state),
        false => Found::theirs(state),
    }
}

/// Returns the pool of the bucket `wanted`, and whom it admits. One with its name that is not the locket's is
/// found too.
pub(crate) async fn pool(
    client: &Client,
    locket: &Locket,
    wanted: Option<&Wanted>,
) -> Result<Resources<State>> {
    let mut resources = Resources::new();
    let Some(wanted) = wanted else {
        return Ok(resources);
    };
    let settings = &wanted.bucket.settings;
    let (pool, found) = (&settings.pool, pooled(client, settings).await?);
    let Some(found) = found.filter(|found| found["state"] != DELETED) else {
        return Ok(resources);
    };
    let ours = locket.marks(found["description"].as_str());
    resources.insert(format!("{POOL}{pool}"), whose(ours, State::Pool {}));
    if ours {
        let providers = format!("{}/{pool}/providers", pools(client));
        let providers: Vec<Value> = client.list::<Vec<_>>(&providers).await?;
        let access = providers.iter().filter_map(access);
        let access = access.map(|(host, access)| {
            let found = Found::ours(State::Access(access));
            (format!("{ACCESS}{host}"), found)
        });
        resources.extend(access);
    }
    Ok(resources)
}

/// Returns the locket's buckets among those `listed`, and which component has each folder of the bucket `wanted`.
/// One with its name that is not the locket's is found too.
pub(crate) async fn buckets(
    client: &Client,
    locket: &Locket,
    wanted: Option<&Wanted>,
    listed: &[wire::Bucket],
) -> Result<Resources<State>> {
    let mut resources = Resources::new();
    if let Some(Wanted { name, .. }) = wanted
        && !listed.iter().any(|bucket| bucket.name == *name)
        && is_elsewhere(client, name).await?
    {
        resources.insert(
            format!("{BUCKET}{name}"),
            Found::theirs(State::Elsewhere {}),
        );
    }
    for bucket in listed {
        // A staging bucket has a host's label too.
        let ours = locket.labels(&bucket.labels) && !bucket.labels.contains_key(HOST);
        let named = wanted.filter(|wanted| wanted.name == bucket.name);
        if ours || named.is_some() {
            let owner = if ours { Owner::Locket } else { Owner::Other };
            let state = State::Bucket(Stored::read(bucket, owner));
            resources.insert(format!("{BUCKET}{}", bucket.name), whose(ours, state));
        }
        if let Some(wanted) = named.filter(|_| ours) {
            let principals = principals(&wanted.bucket.settings);
            let folders = format!("{STORAGE}b/{}/managedFolders", bucket.name);
            let folders = client.list::<Vec<wire::Folder>>(&folders).await?;
            let folders = folders.iter().map(async |folder| {
                let folder = format!("{}/", folder.name.trim_end_matches('/'));
                let policy = policy(client, &bucket.name, &folder).await?;
                let state = State::Folder(granted(&policy, &principals));
                Ok::<_, Error>((format!("{FOLDER}{folder}"), Found::ours(state)))
            });
            resources.extend(try_join_all(folders).await?);
        }
    }
    Ok(resources)
}

/// Returns whether another project has a bucket named `bucket`, which this one lacks. Every bucket of Google's has
/// a name of its own, and one that may not be read exists.
async fn is_elsewhere(client: &Client, bucket: &str) -> Result<bool> {
    let url = format!("{STORAGE}b/{bucket}");
    match client.find::<IgnoredAny>(&url).await {
        Ok(found) => Ok(found.is_some()),
        Err(Error::Provider(provider::Error::Status {
            status: StatusCode::FORBIDDEN,
            ..
        })) => Ok(true),
        Err(error) => Err(error),
    }
}

/// Returns the pool of `settings`, if it exists. Google's name for it has the project's number, by which each
/// host and each policy names the pool too: it fails where `settings` have another.
async fn pooled(client: &Client, settings: &Settings) -> Result<Option<Value>> {
    let url = format!("{}/{}", pools(client), settings.pool);
    let found: Option<Value> = client.find(&url).await?;
    let name = found.as_ref().and_then(|found| found["name"].as_str());
    let number = name.and_then(|name| {
        name.strip_prefix("projects/")?
            .split('/')
            .next()?
            .parse()
            .ok()
    });
    match number {
        Some(number) if number != settings.number => Err(Error::Number {
            project: client.project().to_owned(),
            number,
            said: settings.number,
        }),
        _ => Ok(found),
    }
}

fn pools(client: &Client) -> String {
    let project = client.project();
    format!("{IAM}projects/{project}/locations/global/workloadIdentityPools")
}

fn provider_url(client: &Client, pool: &str, host: &str) -> String {
    format!("{}/{pool}/providers/{PROVIDER}{host}", pools(client))
}

fn folder_policy(bucket: &str, folder: &str) -> String {
    let folder = utf8_percent_encode(folder, NON_ALPHANUMERIC);
    format!("{STORAGE}b/{bucket}/managedFolders/{folder}/iam")
}

async fn policy(client: &Client, bucket: &str, folder: &str) -> Result<Value> {
    let policy = client.find(&folder_policy(bucket, folder)).await?;
    Ok(policy.unwrap_or_else(|| json!({ "bindings": [] })))
}

const DELETED: &str = "DELETED";

/// Returns the body of the provider that admits `access`.
fn body(access: &Access) -> Result<Value> {
    let key: Value = serde_json::from_str(&access.key).map_err(Error::Jwk)?;
    Ok(json!({
        "oidc": {
            "issuerUri": access.issuer,
            "jwksJson": json!({ "keys": [key] }).to_string(),
        },
        "attributeMapping": { "google.subject": "assertion.sub" },
        "attributeCondition": access.condition,
    }))
}

/// Returns the host whose provider `listed` is, and whom it admits. What is not as [`body`] writes it is given
/// as it is, so that it equals nothing that is wanted.
fn access(listed: &Value) -> Option<(String, Access)> {
    let (_, id) = listed["name"].as_str()?.rsplit_once('/')?;
    let host = id.strip_prefix(PROVIDER)?.to_owned();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let keys = text(&listed["oidc"]["jwksJson"]);
    let parsed: Value = serde_json::from_str(&keys).unwrap_or_default();
    let access = Access {
        issuer: text(&listed["oidc"]["issuerUri"]),
        key: match parsed["keys"].as_array().map(Vec::as_slice) {
            Some([key]) => key.to_string(),
            _ => keys,
        },
        condition: text(&listed["attributeCondition"]),
    };
    Some((host, access))
}

/// Returns the components to which `policy` gives [`ROLE`], of those whose principals begin with `principals`.
fn granted(policy: &Value, principals: &str) -> Folder {
    let bindings = policy["bindings"].as_array().into_iter().flatten();
    let members = bindings
        .filter(|binding| binding["role"] == ROLE)
        .filter_map(|binding| binding["members"].as_array())
        .flatten();
    let components = members.filter_map(|member| member.as_str()?.strip_prefix(principals));
    Folder {
        components: components.map(str::to_owned).collect(),
    }
}

/// Returns `policy` with [`ROLE`] given to `components`, and to no other whose principal begins with
/// `principals`. All else stays, its etag too, by which Google refuses the policy if another has changed it
/// since.
fn granting(mut policy: Value, principals: &str, components: &BTreeSet<String>) -> Value {
    let mut bindings = policy["bindings"].as_array().cloned().unwrap_or_default();
    for binding in bindings
        .iter_mut()
        .filter(|binding| binding["role"] == ROLE)
    {
        if let Some(members) = binding["members"].as_array_mut() {
            members.retain(|member| {
                !(member.as_str()).is_some_and(|member| member.starts_with(principals))
            });
        }
    }
    bindings.retain(|binding| binding["members"] != json!([]));
    if !components.is_empty() {
        let members = components.iter();
        let members = members.map(|component| format!("{principals}{component}"));
        bindings.push(json!({ "role": ROLE, "members": members.collect::<Vec<_>>() }));
    }
    policy["bindings"] = Value::Array(bindings);
    policy
}

impl Making<'_> {
    pub(crate) async fn store(&self, step: &Step) -> Result<()> {
        let client = self.client;
        let write = |method, url: String, body: Value| async move {
            client.write(self.permit, method, &url, json(&body)).await
        };
        match step {
            Step::MakePool(pool) => {
                let url = format!("{}/{pool}", pools(client));
                let body = json!({ "description": self.locket.owner() });
                if client.find::<Value>(&url).await?.is_some() {
                    self.identity(Method::POST, &format!("{url}:undelete"), None)
                        .await?;
                    let url = format!("{url}?updateMask=description");
                    return self.identity(Method::PATCH, &url, Some(&body)).await;
                }
                let url = format!("{}?workloadIdentityPoolId={pool}", pools(client));
                self.identity(Method::POST, &url, Some(&body)).await
            }
            Step::MakeBucket { bucket, stored } => {
                let mut body = stored.body();
                body["name"] = json!(bucket);
                body["location"] = json!(stored.location);
                body["labels"] = json!({ LOCKET: self.locket.label() });
                body["iamConfiguration"] = json!({
                    "uniformBucketLevelAccess": { "enabled": true },
                    "publicAccessPrevention": "enforced",
                });
                let url = format!("{STORAGE}b?project={}", client.project());
                write(Method::POST, url, body).await
            }
            Step::SetBucket { bucket, stored } => {
                write(Method::PATCH, format!("{STORAGE}b/{bucket}"), stored.body()).await
            }
            Step::Release { bucket, next } => {
                if let Some(next) = next {
                    let has: Option<wire::Bucket> =
                        client.find(&format!("{STORAGE}b/{next}")).await?;
                    let exists = has.is_some();
                    if !has.is_some_and(|has| self.locket.labels(&has.labels)) {
                        let next = next.clone();
                        return Err(Error::Next { next, exists });
                    }
                }
                let body = json!({ "labels": { LOCKET: null } });
                write(Method::PATCH, format!("{STORAGE}b/{bucket}"), body).await
            }
            Step::Admit { pool, host, access } => {
                let (url, body) = (provider_url(client, pool, host), body(access)?);
                let Some(has) = client.find::<Value>(&url).await? else {
                    let id = format!("workloadIdentityPoolProviderId={PROVIDER}{host}");
                    let url = format!("{}/{pool}/providers?{id}", pools(client));
                    return self.identity(Method::POST, &url, Some(&body)).await;
                };
                if has["state"] == DELETED {
                    let undelete = format!("{url}:undelete");
                    self.identity(Method::POST, &undelete, None).await?;
                }
                let url = format!(
                    "{url}?updateMask=oidc.issuerUri,oidc.jwksJson,attributeMapping,attributeCondition"
                );
                self.identity(Method::PATCH, &url, Some(&body)).await
            }
            Step::Dismiss { pool, host } => {
                client
                    .remove(self.permit, &provider_url(client, pool, host))
                    .await
            }
            Step::MakeFolder { bucket, folder } => {
                let url = format!("{STORAGE}b/{bucket}/managedFolders");
                write(Method::POST, url, json!({ "name": folder })).await
            }
            Step::Grant {
                bucket,
                folder,
                settings,
                components,
            } => {
                pooled(client, settings).await?;
                let policy = policy(client, bucket, folder).await?;
                let granting = granting(policy, &principals(settings), components);
                write(Method::PUT, folder_policy(bucket, folder), granting).await
            }
        }
    }

    /// Sends `method` to `url` of the identity API, and waits for the operation that it begins.
    async fn identity(&self, method: Method, url: &str, body: Option<&Value>) -> Result<()> {
        let body = body.map_or_else(Bytes::new, json);
        self.client
            .operate::<Longrunning>(self.permit, method, url, body)
            .await
    }
}

#[cfg(test)]
mod tests {
    use controller::test::plans_once;

    use super::*;
    use crate::GoogleCloud;

    const CLOUD: Name = Name::from_static("cloud");
    const VM: Name = Name::from_static("vm");
    const NIXOS: &str = "component:nixos@cloud";

    fn wanted() -> Wanted {
        let folders = [
            ("log/", "component:database@cloud"),
            ("backup/cloud/", NIXOS),
        ];
        let folders = folders.map(|(folder, component)| (folder.to_owned(), component.to_owned()));
        let bucket = declaration::Bucket {
            issuer: "https://relay.example.org".to_owned(),
            hosts: [(CLOUD, r#"{"crv":"P-256","kty":"EC"}"#.to_owned())].into(),
            folders: folders.into(),
            settings: Settings {
                location: "us-central1".to_owned(),
                storage_class: None,
                number: 1,
                pool: "locket-home".to_owned(),
            },
        };
        let name = "home".to_owned();
        Wanted { name, bucket }
    }

    /// Returns what a project has once `wanted` is made.
    fn made(wanted: &Wanted) -> Resources<State> {
        let stored = Stored::from(&wanted.bucket.settings);
        let mut found = Resources::from([
            ("pool locket-home".to_owned(), Found::ours(State::Pool {})),
            ("bucket home".to_owned(), Found::ours(State::Bucket(stored))),
        ]);
        let access = Access {
            issuer: wanted.bucket.issuer.clone(),
            key: wanted.bucket.hosts[&CLOUD].clone(),
            condition: admits(&CLOUD, wanted.bucket.folders.values()),
        };
        found.insert(
            "access cloud".to_owned(),
            Found::ours(State::Access(access)),
        );
        for (folder, component) in &wanted.bucket.folders {
            let components = [component.clone()].into();
            let state = State::Folder(Folder { components });
            found.insert(format!("folder {folder}"), Found::ours(state));
        }
        found
    }

    /// Returns the plan that turns `found` into `wanted`.
    fn planned(wanted: Option<&Wanted>, found: &Resources<State>) -> Vec<Change<State, Step>> {
        let all = crate::Wanted {
            storage: wanted.cloned(),
            ..crate::Wanted::default()
        };
        plans_once::<GoogleCloud>(&all, found);
        plan(wanted, found)
    }

    fn named(changes: &[Change<State, Step>]) -> Vec<&str> {
        changes
            .iter()
            .map(|change| change.resource.as_str())
            .collect()
    }

    #[test]
    fn a_bucket_is_made_with_a_folder_for_each_component_and_then_changes_nothing() {
        let wanted = wanted();
        let changes = planned(Some(&wanted), &Resources::new());
        let resources = [
            "pool locket-home",
            "bucket home",
            "access cloud",
            "folder backup/cloud/",
            "folder log/",
        ];
        assert_eq!(named(&changes), resources);
        assert_eq!(planned(Some(&wanted), &made(&wanted)), []);
    }

    #[test]
    fn nothing_is_made_in_a_bucket_or_a_pool_of_somebody_elses() {
        let wanted = wanted();
        for theirs in ["pool locket-home", "bucket home"] {
            let mut found = made(&wanted);
            found.retain(|resource, _| resource == theirs);
            let found_there = found.get_mut(theirs).expect("it is found");
            found_there.ours = false;
            if let State::Bucket(stored) = &mut found_there.state {
                stored.owner = Owner::Other;
            }
            let changes = planned(Some(&wanted), &found);
            let within =
                |change: &&str| change.starts_with("access") || change.starts_with("folder");
            assert!(!named(&changes).iter().any(within), "{theirs}: {changes:?}");
            assert!(named(&changes).contains(&theirs), "{theirs}: {changes:?}");
        }
    }

    #[test]
    fn a_bucket_changes_its_class_in_place_and_never_leaves_its_location() {
        let (mut wanted, found) = (wanted(), made(&wanted()));
        wanted.bucket.settings.storage_class = Some("nearline".to_owned());
        let changes = planned(Some(&wanted), &found);
        assert_eq!(named(&changes), ["bucket home"]);
        assert!(matches!(
            changes[0].steps.as_deref(),
            Ok([Step::SetBucket { .. }])
        ));
        wanted.bucket.settings.location = "us".to_owned();
        let refused = "a bucket cannot leave its location, US-CENTRAL1".to_owned();
        assert_eq!(planned(Some(&wanted), &found)[0].steps, Err(refused));
    }

    #[test]
    fn a_host_that_is_gone_has_no_access_and_its_folder_stays() {
        let (mut wanted, found) = (wanted(), made(&wanted()));
        wanted.bucket.hosts = [(VM, wanted.bucket.hosts[&CLOUD].clone())].into();
        wanted.bucket.folders.remove("backup/cloud/");
        let changes = planned(Some(&wanted), &found);
        assert_eq!(
            named(&changes),
            ["access vm", "access cloud", "folder backup/cloud/"]
        );
        let nobody = State::Folder(Folder::default());
        assert_eq!((&changes[1].to, &changes[2].to), (&None, &Some(nobody)));
    }

    #[test]
    fn the_bucket_is_let_go_as_a_loss_where_another_is_wanted_or_none_and_nothing_is_deleted() {
        let mut other = wanted();
        other.name = "another".to_owned();
        for wanted_now in [None, Some(&other)] {
            let changes = planned(wanted_now, &made(&wanted()));
            let lost = changes.iter().filter(|change| change.loses.is_some());
            let lost: Vec<_> = lost
                .map(|change| (change.resource.as_str(), change.steps.as_deref()))
                .collect();
            let release = [Step::Release {
                bucket: "home".to_owned(),
                next: wanted_now.map(|wanted| wanted.name.clone()),
            }];
            assert_eq!(lost, [("bucket home", Ok(&release[..]))]);
            assert!(changes.iter().all(|change| change.to.is_some()));
        }
    }

    #[test]
    fn a_host_is_admitted_as_each_of_its_own_components_that_has_a_folder() {
        let folders = wanted().bucket.folders;
        let both = "assertion.sub in ['component:database@cloud', 'component:nixos@cloud']";
        assert_eq!(admits(&CLOUD, folders.values()), both);
        assert_eq!(admits(&VM, folders.values()), "assertion.sub in []");
    }

    #[test]
    fn a_provider_that_admits_more_than_its_host_is_not_as_wanted() {
        let access = |condition: &str| Access {
            issuer: "https://relay.example.org".to_owned(),
            key: r#"{"crv":"P-256","kty":"EC"}"#.to_owned(),
            condition: condition.to_owned(),
        };
        let own = access("assertion.sub in ['component:nixos@cloud']");
        let mut provider = body(&own).expect("the provider");
        provider["name"] = json!("projects/1/providers/host-cloud");
        assert_eq!(
            super::access(&provider),
            Some(("cloud".to_owned(), own.clone()))
        );
        provider["attributeCondition"] = json!("true");
        assert_eq!(
            super::access(&provider),
            Some(("cloud".to_owned(), access("true")))
        );
    }

    #[test]
    fn a_grant_replaces_the_pools_components_and_keeps_every_other_member() {
        let ours = principals(&wanted().bucket.settings);
        let (user, old) = ("user:user@example.org", format!("{ours}old"));
        let owner = json!({ "role": "roles/storage.admin", "members": ["user:user@example.org"] });
        let policy = json!({
            "etag": "CAE=",
            "bindings": [owner, { "role": ROLE, "members": [user, old] }],
        });
        let components: BTreeSet<String> = [NIXOS.to_owned()].into();
        let after = granting(policy, &ours, &components);
        let expected = json!({
            "etag": "CAE=",
            "bindings": [
                owner,
                { "role": ROLE, "members": [user] },
                { "role": ROLE, "members": [format!("{ours}{NIXOS}")] },
            ],
        });
        assert_eq!(after, expected);
        assert_eq!(granted(&after, &ours), Folder { components });
    }
}
