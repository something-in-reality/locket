//! A host's bucket as a Cloud Storage bucket, and the workload identity pool through which its host, and
//! no other, writes it.
//!
//! The declaration names the bucket and its writer; the project's settings, `buckets`, say where the
//! project's buckets are and of which storage class. A bucket is the locket's by its label.
//!
//! No host has a key of Google's. It exchanges a token that its own kernel signs, through the locket's
//! *pool*, `locket-<id>`. The pool has a provider for each bucket, whose description is the bucket's name.
//! It admits a token only from the issuer that the declaration names, signed by the writer's key, with the
//! writer as its subject, and that subject has [`ROLE`] on its own bucket alone.
//!
//! Google keeps a deleted pool or provider for 30 days, and makes no other of its id meanwhile, so one
//! that is needed again is undeleted.

use std::collections::{BTreeMap, BTreeSet};

use aws_lc_rs::digest;
use bytes::Bytes;
use http::{Method, StatusCode};
use infrastructure::http::json;
use locket::schema::declaration;
use maker::{Change, Found, Things};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::State;
use crate::account::Buckets;
use crate::client::{Client, IAM, STORAGE};
use crate::error::{Error, Result};
use crate::machine::{HOST, LOCKET, Locket, Making};
use crate::wire::{self, Longrunning};

/// The role that a writer has on its bucket.
const ROLE: &str = "roles/storage.objectAdmin";

/// The most characters of the id of a pool or a provider.
const LONGEST: usize = 32;

/// The thing that is the locket's pool. A locket has one in a project.
pub(crate) const POOL: &str = "pool";

/// A bucket that the declaration wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    /// Where it is kept, or `None` if the project's settings have no `buckets`.
    pub(crate) stored: Option<Stored>,
    pub(crate) writer: Writer,
}

/// Where and how Cloud Storage keeps a bucket, in upper case as it writes both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Stored {
    pub(crate) location: String,
    pub(crate) storage_class: String,
}

impl From<&Buckets> for Stored {
    /// Returns where and how a project whose settings are `buckets` keeps each of its buckets.
    fn from(buckets: &Buckets) -> Stored {
        let class = buckets.storage_class.as_deref().unwrap_or("STANDARD");
        Stored {
            location: buckets.location.to_ascii_uppercase(),
            storage_class: class.to_ascii_uppercase(),
        }
    }
}

/// Whose token is exchanged for access to a bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Writer {
    pub(crate) issuer: String,
    pub(crate) subject: String,
    /// The JWK of the key that signs the token.
    pub(crate) key: String,
}

impl Writer {
    /// Returns `writer`, whose host signs its tokens with the key of the JWK `key`.
    pub(crate) fn new(writer: &declaration::Writer, key: &str) -> Writer {
        Writer {
            issuer: writer.issuer.clone(),
            subject: writer.subject.clone(),
            key: key.to_owned(),
        }
    }
}

/// What a project has of a host's bucket.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Bucket {
    pub(crate) stored: Option<Stored>,
    /// Whom its provider in the pool admits.
    pub(crate) writer: Option<Writer>,
    /// The subjects of the pool that have [`ROLE`] on it.
    pub(crate) granted: BTreeSet<String>,
}

/// One step of a change of the locket's pool, or of a bucket, by its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Makes the pool.
    MakePool,
    /// Deletes the pool, with its providers.
    DeletePool,
    /// Makes the bucket.
    Make { bucket: String, stored: Stored },
    /// Sets the storage class of the bucket's new objects.
    Class { bucket: String, class: String },
    /// Deletes the bucket, which Google refuses while it has objects.
    Delete { bucket: String },
    /// Makes the bucket's provider admit `writer` alone.
    Admit { bucket: String, writer: Writer },
    /// Deletes the bucket's provider.
    Dismiss { bucket: String },
    /// Gives [`ROLE`] on the bucket to `subjects`, and to no other subject of the pool.
    Grant {
        bucket: String,
        subjects: BTreeSet<String>,
    },
}

/// Returns the name of the thing that is `bucket`.
fn thing(bucket: &str) -> String {
    format!("bucket {bucket}")
}

/// Returns the changes that turn what a project has, `found`, into the buckets `wanted`: the pool before
/// the first, and gone after the last.
pub(crate) fn plan(wanted: &BTreeMap<String, Wanted>, found: &Things<State>) -> Vec<Change<Step>> {
    let mut changes = Vec::new();
    let pool = found.contains_key(POOL);
    if !wanted.is_empty() && !pool {
        changes.push(Change::to(POOL, &State::Pool, vec![Step::MakePool]));
    }
    let nothing = Bucket::default();
    for (bucket, wanted) in wanted {
        let has = match found.get(&thing(bucket)).map(|found| &found.state) {
            Some(State::Bucket(has)) => has,
            _ => &nothing,
        };
        changes.extend(change(bucket, wanted, has));
    }
    for (name, found) in found {
        let State::Bucket(has) = &found.state else {
            continue;
        };
        let bucket = name.strip_prefix("bucket ").unwrap_or(name).to_owned();
        if wanted.contains_key(&bucket) {
            continue;
        }
        let mut steps = Vec::new();
        if has.writer.is_some() {
            let bucket = bucket.clone();
            steps.push(Step::Dismiss { bucket });
        }
        if has.stored.is_some() {
            steps.push(Step::Delete { bucket });
        }
        changes.push(Change::delete(name, steps));
    }
    if wanted.is_empty() && pool {
        changes.push(Change::delete(POOL, vec![Step::DeletePool]));
    }
    changes
}

/// Returns the change that turns `has`, what a project has of `bucket`, into `wanted`, or `None` where it
/// is as wanted.
fn change(bucket: &str, wanted: &Wanted, has: &Bucket) -> Option<Change<Step>> {
    let Wanted { stored, writer } = wanted;
    let to = Bucket {
        stored: stored.clone(),
        writer: Some(writer.clone()),
        granted: [writer.subject.clone()].into(),
    };
    let change = |steps| Change::to(thing(bucket), &State::Bucket(to.clone()), steps);
    let Some(stored) = stored else {
        return Some(change(Vec::new()).refused("the project's settings have no `buckets`"));
    };
    if *has == to {
        return None;
    }
    let bucket = || bucket.to_owned();
    let mut steps = Vec::new();
    match &has.stored {
        None => steps.push(Step::Make {
            bucket: bucket(),
            stored: stored.clone(),
        }),
        Some(had) if had.location != stored.location => {
            let why = format!("a bucket cannot leave its location, {}", had.location);
            return Some(change(Vec::new()).refused(why));
        }
        Some(had) if had.storage_class != stored.storage_class => steps.push(Step::Class {
            bucket: bucket(),
            class: stored.storage_class.clone(),
        }),
        Some(_) => {}
    }
    if has.writer != to.writer {
        steps.push(Step::Admit {
            bucket: bucket(),
            writer: writer.clone(),
        });
    }
    if has.granted != to.granted {
        steps.push(Step::Grant {
            bucket: bucket(),
            subjects: to.granted.clone(),
        });
    }
    Some(change(steps))
}

/// Returns the locket's pool in the project of `client`, and of the project's buckets, `listed`, each that
/// the locket made and each that has a name of `wanted`. A bucket that its writer can write has the outputs
/// `url` and `audience`: its URL, and the audience of the token that Google exchanges for access to it.
pub(crate) async fn find<'a>(
    client: &Client,
    locket: &Locket,
    wanted: impl IntoIterator<Item = &'a String>,
    listed: &[wire::Bucket],
) -> Result<Things<State>> {
    let pool = Pool { client, locket };
    let has = pool.read().await?;
    let wanted: BTreeSet<&String> = wanted.into_iter().collect();
    let mut buckets: BTreeMap<String, (Bucket, bool)> = BTreeMap::new();
    for bucket in listed {
        // A staging bucket has a host's label too.
        let ours = locket.labels(&bucket.labels) && !bucket.labels.contains_key(HOST);
        if !ours && !wanted.contains(&bucket.name) {
            continue;
        }
        let stored = Stored {
            location: bucket.location.to_ascii_uppercase(),
            storage_class: bucket.storage_class.to_ascii_uppercase(),
        };
        let granted = match &has {
            Some(has) if ours => {
                let policy = pool.policy(&bucket.name).await?;
                granted(&policy, &pool.principals(&has.number))
            }
            _ => BTreeSet::new(),
        };
        let has = Bucket {
            stored: Some(stored),
            writer: None,
            granted,
        };
        buckets.insert(bucket.name.clone(), (has, ours));
    }
    let writers = has.iter().flat_map(|has| &has.writers);
    for (bucket, writer) in writers {
        let (has, _) = buckets
            .entry(bucket.clone())
            .or_insert_with(|| (Bucket::default(), true));
        has.writer = Some(writer.clone());
    }
    let mut things = Things::new();
    for (name, (bucket, ours)) in buckets {
        let writes = |writer: &Writer| bucket.granted.contains(&writer.subject);
        let ready = bucket.stored.is_some() && bucket.writer.as_ref().is_some_and(writes);
        let state = State::Bucket(bucket);
        let mut found = match ours {
            true => Found::ours(state),
            false => Found::theirs(state),
        };
        if let Some(has) = has.as_ref().filter(|_| ready) {
            let audience = pool.audience(&has.number, &name);
            found = found.output("url", format!("gs://{name}"));
            found = found.output("audience", audience);
        }
        things.insert(thing(&name), found);
    }
    if let Some(has) = has {
        let pool = match has.ours {
            true => Found::ours(State::Pool),
            false => Found::theirs(State::Pool),
        };
        things.insert(POOL.to_owned(), pool);
    }
    Ok(things)
}

/// What a project has of the locket's pool.
struct Has {
    /// Whether the locket made it.
    ours: bool,
    /// The project's number, which IAM names it by.
    number: String,
    /// Whom the provider of each bucket admits.
    writers: BTreeMap<String, Writer>,
}

/// The locket's pool in the project of a client.
struct Pool<'a> {
    client: &'a Client,
    locket: &'a Locket,
}

impl Pool<'_> {
    /// Returns the pool's id: `locket-` and the start of the locket's id.
    fn id(&self) -> String {
        let mut id = format!("locket-{}", self.locket.label());
        id.truncate(LONGEST);
        id
    }

    /// Returns the URL of the pools of the project.
    fn pools(&self) -> String {
        let project = self.client.project();
        format!("{IAM}projects/{project}/locations/global/workloadIdentityPools")
    }

    /// Returns the URL of the pool.
    fn url(&self) -> String {
        format!("{}/{}", self.pools(), self.id())
    }

    /// Returns the URL of the provider of `bucket`.
    fn provider(&self, bucket: &str) -> String {
        format!("{}/providers/{}", self.url(), provider(bucket))
    }

    /// Returns the name, as IAM writes it, of the pool in the project numbered `number`.
    fn name(&self, number: &str) -> String {
        let id = self.id();
        format!("iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{id}")
    }

    /// Returns what the name of each subject of the pool as a principal begins with.
    fn principals(&self, number: &str) -> String {
        format!("principal://{}/subject/", self.name(number))
    }

    /// Returns the audience of the tokens that the provider of `bucket` admits.
    fn audience(&self, number: &str, bucket: &str) -> String {
        format!("//{}/providers/{}", self.name(number), provider(bucket))
    }

    /// Returns what the project has of the pool, or `None` if it does not exist, or is deleted.
    async fn read(&self) -> Result<Option<Has>> {
        let Some(pool) = self.client.find::<Value>(&self.url()).await? else {
            return Ok(None);
        };
        if pool["state"] == DELETED {
            return Ok(None);
        }
        let listed: Vec<Value> = self
            .client
            .list::<Vec<_>>(&format!("{}/providers", self.url()))
            .await?;
        Ok(Some(Has {
            ours: self.locket.marks(pool["description"].as_str()),
            number: self.number().await?,
            writers: listed.iter().filter_map(admitted).collect(),
        }))
    }

    /// Returns the project's number.
    async fn number(&self) -> Result<String> {
        let project = self.client.project();
        let url = format!("https://cloudresourcemanager.googleapis.com/v3/projects/{project}");
        let found: Option<Value> = self.client.find(&url).await?;
        let name = found.as_ref().and_then(|found| found["name"].as_str());
        let number = name.and_then(|name| name.strip_prefix("projects/"));
        number.map(str::to_owned).ok_or_else(|| Error::Project {
            project: project.to_owned(),
        })
    }

    /// Returns the policy of `bucket`, which is empty if the bucket does not exist.
    async fn policy(&self, bucket: &str) -> Result<Value> {
        let policy = self.client.find(&policy(bucket)).await?;
        Ok(policy.unwrap_or_else(|| json!({ "bindings": [] })))
    }
}

/// The state of a pool or a provider that is deleted.
const DELETED: &str = "DELETED";

/// Returns the URL of the policy of `bucket`.
fn policy(bucket: &str) -> String {
    format!("{STORAGE}b/{bucket}/iam")
}

/// Returns the id of the provider of `bucket`: `b-` and the start of the hash of its name, which can be
/// longer than an id.
fn provider(bucket: &str) -> String {
    let hash = digest::digest(&digest::SHA256, bucket.as_bytes());
    let hash = hash.as_ref().iter().map(|byte| format!("{byte:02x}"));
    let mut id = format!("b-{}", hash.collect::<String>());
    id.truncate(LONGEST);
    id
}

/// What the condition of a provider that admits one subject has before the subject, and after it.
const CONDITION: (&str, &str) = ("assertion.sub == '", "'");

/// Returns the body of the provider of `bucket` that admits `writer`.
///
/// # Errors
///
/// Returns [`Error::Jwk`] if the writer's key is not JSON.
fn body(bucket: &str, writer: &Writer) -> Result<Value> {
    let key: Value = serde_json::from_str(&writer.key).map_err(Error::Jwk)?;
    let (before, after) = CONDITION;
    Ok(json!({
        "description": bucket,
        "oidc": {
            "issuerUri": writer.issuer,
            "jwksJson": json!({ "keys": [key] }).to_string(),
        },
        "attributeMapping": { "google.subject": "assertion.sub" },
        "attributeCondition": format!("{before}{}{after}", writer.subject),
    }))
}

/// Returns the bucket whose provider `listed` is, and whom it admits. What is not as [`body`] writes it is
/// given as it is, so that it equals no writer that is wanted.
fn admitted(listed: &Value) -> Option<(String, Writer)> {
    let bucket = listed["description"].as_str()?.to_owned();
    let condition = listed["attributeCondition"].as_str().unwrap_or_default();
    let (before, after) = CONDITION;
    let subject = condition
        .strip_prefix(before)
        .and_then(|condition| condition.strip_suffix(after));
    let keys = listed["oidc"]["jwksJson"].as_str().unwrap_or_default();
    let parsed: Value = serde_json::from_str(keys).unwrap_or_default();
    let key = match parsed["keys"].as_array().map(Vec::as_slice) {
        Some([key]) => key.to_string(),
        _ => keys.to_owned(),
    };
    let writer = Writer {
        issuer: listed["oidc"]["issuerUri"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        subject: subject.unwrap_or(condition).to_owned(),
        key,
    };
    Some((bucket, writer))
}

/// Returns the subjects that `policy` gives [`ROLE`], of those whose principals begin with `principals`.
fn granted(policy: &Value, principals: &str) -> BTreeSet<String> {
    let bindings = policy["bindings"].as_array().into_iter().flatten();
    let members = bindings
        .filter(|binding| binding["role"] == ROLE)
        .filter_map(|binding| binding["members"].as_array())
        .flatten();
    let subjects = members.filter_map(|member| member.as_str()?.strip_prefix(principals));
    subjects.map(str::to_owned).collect()
}

/// Returns `policy` with [`ROLE`] given to `subjects`, and to no other whose principal begins with
/// `principals`. All else that the policy has stays, its etag too, by which Google refuses it if another
/// has changed the policy since.
fn grant(mut policy: Value, principals: &str, subjects: &BTreeSet<String>) -> Value {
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
    let members = subjects
        .iter()
        .map(|subject| format!("{principals}{subject}"));
    let members: Vec<String> = members.collect();
    if !members.is_empty() {
        bindings.push(json!({ "role": ROLE, "members": members }));
    }
    policy["bindings"] = Value::Array(bindings);
    policy
}

impl Making<'_> {
    /// Makes `step` of a bucket or of the pool.
    ///
    /// # Errors
    ///
    /// Returns the error of Google's APIs.
    pub(crate) async fn store(&self, step: &Step) -> Result<()> {
        let client = self.client;
        let pool = Pool {
            client,
            locket: self.locket,
        };
        match step {
            Step::MakePool => {
                let url = pool.url();
                // One that is there is deleted, as the plan has none.
                if client.find::<IgnoredAny>(&url).await?.is_some() {
                    return self
                        .identity(Method::POST, &format!("{url}:undelete"), None)
                        .await;
                }
                let url = format!("{}?workloadIdentityPoolId={}", pool.pools(), pool.id());
                let body = json!({ "description": self.locket.owner() });
                self.identity(Method::POST, &url, Some(&body)).await
            }
            Step::DeletePool => client.remove(self.permit, &pool.url()).await,
            Step::Make { bucket, stored } => {
                let url = format!("{STORAGE}b?project={}", client.project());
                let body = json!({
                    "name": bucket,
                    "location": stored.location,
                    "storageClass": stored.storage_class,
                    "labels": { LOCKET: self.locket.label() },
                    "iamConfiguration": {
                        "uniformBucketLevelAccess": { "enabled": true },
                        "publicAccessPrevention": "enforced",
                    },
                });
                client
                    .write(self.permit, Method::POST, &url, json(&body))
                    .await
            }
            Step::Class { bucket, class } => {
                let url = format!("{STORAGE}b/{bucket}");
                let body = json!({ "storageClass": class });
                client
                    .write(self.permit, Method::PATCH, &url, json(&body))
                    .await
            }
            Step::Delete { bucket } => {
                let url = format!("{STORAGE}b/{bucket}");
                let removed = client.remove(self.permit, &url).await;
                removed.map_err(|error| match error {
                    Error::Infrastructure(
                        full @ infrastructure::Error::Status {
                            status: StatusCode::CONFLICT,
                            ..
                        },
                    ) => Error::Full(full),
                    error => error,
                })
            }
            Step::Admit { bucket, writer } => {
                let (url, body) = (pool.provider(bucket), body(bucket, writer)?);
                let Some(has) = client.find::<Value>(&url).await? else {
                    let url = format!(
                        "{}/providers?workloadIdentityPoolProviderId={}",
                        pool.url(),
                        provider(bucket)
                    );
                    return self.identity(Method::POST, &url, Some(&body)).await;
                };
                if has["state"] == DELETED {
                    let undelete = format!("{url}:undelete");
                    self.identity(Method::POST, &undelete, None).await?;
                }
                let url = format!(
                    "{url}?updateMask=description,oidc.issuerUri,oidc.jwksJson,attributeMapping,attributeCondition"
                );
                self.identity(Method::PATCH, &url, Some(&body)).await
            }
            Step::Dismiss { bucket } => client.remove(self.permit, &pool.provider(bucket)).await,
            Step::Grant { bucket, subjects } => {
                let principals = pool.principals(&pool.number().await?);
                let granted = grant(pool.policy(bucket).await?, &principals, subjects);
                let url = policy(bucket);
                client
                    .write(self.permit, Method::PUT, &url, json(&granted))
                    .await
            }
        }
    }

    /// Sends `method` to `url` of the identity API with `body`, and waits for the operation that it begins.
    async fn identity(&self, method: Method, url: &str, body: Option<&Value>) -> Result<()> {
        let body = body.map_or_else(Bytes::new, json);
        self.client
            .operate::<Longrunning>(self.permit, method, url, body)
            .await
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::identity::{Name, Root, Seed, jwk};

    use super::*;

    /// The bucket of the tests.
    const BACKUP: &str = "acme-test-forge-backup";

    /// Returns the writer that the declaration names for a bucket of `host`.
    fn writer(host: &str) -> Writer {
        let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("a seed");
        let name: Name = host.parse().expect("a name");
        let writer = declaration::Writer {
            issuer: "https://relay.example.org".to_owned(),
            subject: format!("component:nixos@{host}"),
        };
        Writer::new(&writer, &jwk(&root.child(&name).p256_key()))
    }

    /// Returns [`BACKUP`] as the declaration wants it, in the storage class `class`.
    fn wanted(class: &str) -> BTreeMap<String, Wanted> {
        let settings = Buckets {
            location: "us-central1".to_owned(),
            storage_class: Some(class.to_owned()),
        };
        let wanted = Wanted {
            stored: Some(Stored::from(&settings)),
            writer: writer("forge"),
        };
        [(BACKUP.to_owned(), wanted)].into()
    }

    /// Returns a project with the locket's pool and [`BACKUP`], as `change` leaves it.
    fn project(change: impl FnOnce(&mut Bucket)) -> Things<State> {
        let writer = writer("forge");
        let mut bucket = Bucket {
            stored: Some(Stored {
                location: "US-CENTRAL1".to_owned(),
                storage_class: "NEARLINE".to_owned(),
            }),
            granted: [writer.subject.clone()].into(),
            writer: Some(writer),
        };
        change(&mut bucket);
        let bucket = Found::ours(State::Bucket(bucket));
        [
            (POOL.to_owned(), Found::ours(State::Pool)),
            (thing(BACKUP), bucket),
        ]
        .into()
    }

    /// Returns each thing that a change turns `found` into `wanted` by, with its steps, or why it cannot.
    fn planned(
        wanted: &BTreeMap<String, Wanted>,
        found: &Things<State>,
    ) -> Vec<(String, std::result::Result<Vec<Step>, String>)> {
        let changes = plan(wanted, found).into_iter();
        changes.map(|change| (change.thing, change.steps)).collect()
    }

    #[test]
    fn the_first_bucket_makes_the_pool_and_admits_its_writer_alone() {
        let bucket = BACKUP.to_owned();
        let steps = vec![
            Step::Make {
                bucket: bucket.clone(),
                stored: Stored {
                    location: "US-CENTRAL1".to_owned(),
                    storage_class: "NEARLINE".to_owned(),
                },
            },
            Step::Admit {
                bucket: bucket.clone(),
                writer: writer("forge"),
            },
            Step::Grant {
                bucket,
                subjects: ["component:nixos@forge".to_owned()].into(),
            },
        ];
        assert_eq!(
            planned(&wanted("nearline"), &Things::new()),
            [
                (POOL.to_owned(), Ok(vec![Step::MakePool])),
                (thing(BACKUP), Ok(steps)),
            ]
        );
    }

    #[test]
    fn a_bucket_as_the_declaration_wants_it_needs_no_change() {
        assert_eq!(planned(&wanted("nearline"), &project(|_| {})), []);
    }

    #[test]
    fn a_bucket_changes_its_class_and_its_writer_in_place_and_never_its_location() {
        let bucket = || BACKUP.to_owned();
        let other = project(|bucket| bucket.writer = Some(writer("other")));
        let class = Step::Class {
            bucket: bucket(),
            class: "COLDLINE".to_owned(),
        };
        let admit = Step::Admit {
            bucket: bucket(),
            writer: writer("forge"),
        };
        assert_eq!(
            planned(&wanted("coldline"), &other),
            [(thing(BACKUP), Ok(vec![class, admit]))]
        );
        let elsewhere = project(|bucket| {
            let stored = bucket.stored.as_mut().expect("the bucket");
            "US".clone_into(&mut stored.location);
        });
        let refused = "a bucket cannot leave its location, US".to_owned();
        assert_eq!(
            planned(&wanted("nearline"), &elsewhere),
            [(thing(BACKUP), Err(refused))]
        );
    }

    #[test]
    fn the_last_bucket_goes_with_its_provider_and_then_the_pool() {
        let bucket = || BACKUP.to_owned();
        let steps = vec![
            Step::Dismiss { bucket: bucket() },
            Step::Delete { bucket: bucket() },
        ];
        assert_eq!(
            planned(&BTreeMap::new(), &project(|_| {})),
            [
                (thing(BACKUP), Ok(steps)),
                (POOL.to_owned(), Ok(vec![Step::DeletePool])),
            ]
        );
    }

    #[test]
    fn a_provider_is_read_back_as_the_writer_it_was_made_for() {
        let writer = writer("forge");
        let made = body(BACKUP, &writer).expect("the provider");
        assert_eq!(admitted(&made), Some((BACKUP.to_owned(), writer.clone())));
        let mut open = made;
        open["attributeCondition"] = json!("true");
        let (_, admits) = admitted(&open).expect("a provider of a bucket");
        assert_ne!(admits, writer);
        assert!(provider(BACKUP).len() <= LONGEST);
    }

    #[test]
    fn a_grant_replaces_the_pools_subjects_and_keeps_every_other_member() {
        let ours = "principal://iam.googleapis.com/projects/1/pool/subject/";
        let owner =
            json!({ "role": "roles/storage.legacyBucketOwner", "members": ["projectOwner:acme"] });
        let person = json!({ "role": ROLE, "members": ["user:alice@example.org"] });
        let policy = json!({
            "etag": "CAE=",
            "bindings": [
                owner,
                { "role": ROLE, "members": ["user:alice@example.org", format!("{ours}old")] },
            ],
        });
        let subjects: BTreeSet<String> = ["new".to_owned()].into();
        let new = json!({ "role": ROLE, "members": [format!("{ours}new")] });
        let after = grant(policy, ours, &subjects);
        assert_eq!(
            after,
            json!({ "etag": "CAE=", "bindings": [owner, person, new] })
        );
        assert_eq!(granted(&after, ours), subjects);
        assert_eq!(
            grant(after, ours, &BTreeSet::new())["bindings"],
            json!([owner, person])
        );
    }
}
