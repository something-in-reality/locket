//! A host's bucket in Cloud Storage, and the workload identity pool through which its host alone writes it.
//!
//! No host has a key of Google's: it exchanges a token that its own kernel signs. The locket's pool has a
//! provider for each bucket, whose description is the bucket's name and which admits the bucket's writer
//! alone. Google keeps a deleted pool or provider for 30 days, and makes no other of its id meanwhile, so
//! one that is needed again is undeleted.

use std::collections::{BTreeMap, BTreeSet};

use aws_lc_rs::digest;
use bytes::Bytes;
use controller::{Change, Found, Things, Whose};
use http::{Method, StatusCode};
use locket::schema::declaration;
use provider::http::json;
use serde::Serialize;
use serde::de::IgnoredAny;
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

/// Why no bucket gets a writer through a pool that is not the locket's.
const FOREIGN: &str = "the workload identity pool with the locket's name is somebody else's";

/// The name of the pool as a thing.
pub(crate) const POOL: &str = "pool";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) stored: Option<Stored>,
    pub(crate) writer: Writer,
}

/// Where and how Cloud Storage keeps a bucket, in upper case as it writes both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Stored {
    pub(crate) location: String,
    pub(crate) storage_class: String,
}

impl From<&Buckets> for Stored {
    fn from(buckets: &Buckets) -> Stored {
        let class = buckets.storage_class.as_deref().unwrap_or("STANDARD");
        Stored {
            location: buckets.location.to_ascii_uppercase(),
            storage_class: class.to_ascii_uppercase(),
        }
    }
}

/// Whose token is exchanged for access to a bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Writer {
    pub(crate) issuer: String,
    pub(crate) subject: String,
    /// The JWK of the key that signs the token.
    pub(crate) key: String,
}

impl Writer {
    pub(crate) fn new(writer: &declaration::Writer, key: &str) -> Writer {
        Writer {
            issuer: writer.issuer.clone(),
            subject: writer.subject.clone(),
            key: key.to_owned(),
        }
    }
}

/// What a project has of a host's bucket.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Bucket {
    pub(crate) stored: Option<Stored>,
    /// Whom its provider in the pool admits.
    pub(crate) writer: Option<Writer>,
    /// The subjects of the pool that have [`ROLE`] on it.
    pub(crate) granted: BTreeSet<String>,
}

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

fn thing(bucket: &str) -> String {
    format!("bucket {bucket}")
}

/// Returns the changes that turn `found` into the buckets `wanted`: the pool before the first, and gone
/// after the last.
pub(crate) fn plan(wanted: &BTreeMap<String, Wanted>, found: &Things<State>) -> Vec<Change<Step>> {
    let mut changes = Vec::new();
    let pool = found.get(POOL).map(|pool| pool.whose);
    if !wanted.is_empty() && pool.is_none() {
        changes.push(Change::to(POOL, &State::Pool, vec![Step::MakePool]));
    }
    let nothing = Bucket::default();
    for (bucket, wanted) in wanted {
        let has = match found.get(&thing(bucket)).map(|found| &found.state) {
            Some(State::Bucket(has)) => has,
            _ => &nothing,
        };
        let change = change(bucket, wanted, has);
        changes.extend(change.map(|change| match pool {
            Some(Whose::Theirs) => change.refused(FOREIGN),
            _ => change,
        }));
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
    if wanted.is_empty() && pool.is_some() {
        changes.push(Change::delete(POOL, vec![Step::DeletePool]));
    }
    changes
}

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

/// Returns the locket's pool, and of the buckets `listed` those that the locket made and those that have a
/// name of `wanted`. A bucket that its writer can write has the outputs `url`, and `audience`, that of the
/// token to exchange.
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
    ours: bool,
    /// The project's number, by which IAM names it.
    number: String,
    /// Whom the provider of each bucket admits. None is a bucket's in a pool of somebody else's.
    writers: BTreeMap<String, Writer>,
}

struct Pool<'a> {
    client: &'a Client,
    locket: &'a Locket,
}

impl Pool<'_> {
    fn id(&self) -> String {
        let mut id = format!("locket-{}", self.locket.label());
        id.truncate(LONGEST);
        id
    }

    fn pools(&self) -> String {
        let project = self.client.project();
        format!("{IAM}projects/{project}/locations/global/workloadIdentityPools")
    }

    fn url(&self) -> String {
        format!("{}/{}", self.pools(), self.id())
    }

    fn provider(&self, bucket: &str) -> String {
        format!("{}/providers/{}", self.url(), provider(bucket))
    }

    /// Returns the name of the pool as IAM writes it, in the project of `number`.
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

    /// Returns what the project has of the pool, or `None` if there is none, or a deleted one.
    async fn read(&self) -> Result<Option<Has>> {
        let Some(pool) = self.client.find::<Value>(&self.url()).await? else {
            return Ok(None);
        };
        if pool["state"] == DELETED {
            return Ok(None);
        }
        let ours = self.locket.marks(pool["description"].as_str());
        let listed: Vec<Value> = match ours {
            true => {
                let providers = format!("{}/providers", self.url());
                self.client.list::<Vec<_>>(&providers).await?
            }
            false => Vec::new(),
        };
        Ok(Some(Has {
            ours,
            number: self.number().await?,
            writers: listed.iter().filter_map(admitted).collect(),
        }))
    }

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

    async fn policy(&self, bucket: &str) -> Result<Value> {
        let policy = self.client.find(&policy(bucket)).await?;
        Ok(policy.unwrap_or_else(|| json!({ "bindings": [] })))
    }
}

const DELETED: &str = "DELETED";

fn policy(bucket: &str) -> String {
    format!("{STORAGE}b/{bucket}/iam")
}

/// Returns the id of the provider of `bucket`, made of a hash, as a bucket's name can be longer than an id.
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
/// `principals`. All else stays, its etag too, by which Google refuses the policy if another has changed it
/// since.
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
                    Error::Provider(
                        full @ provider::Error::Status {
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
    use super::*;

    const BACKUP: &str = "project-test-host-backup";

    fn writer() -> Writer {
        Writer {
            issuer: "https://relay.example.org".to_owned(),
            subject: "component:nixos@host".to_owned(),
            key: r#"{"crv":"P-256","kty":"EC"}"#.to_owned(),
        }
    }

    fn stored(location: &str, class: &str) -> Option<Stored> {
        Some(Stored {
            location: location.to_owned(),
            storage_class: class.to_owned(),
        })
    }

    #[test]
    fn a_bucket_changes_its_class_in_place_and_never_leaves_its_location() {
        let has = Bucket {
            stored: stored("US-CENTRAL1", "NEARLINE"),
            writer: Some(writer()),
            granted: [writer().subject].into(),
        };
        let steps = |stored| {
            let writer = writer();
            let change = change(BACKUP, &Wanted { stored, writer }, &has).expect("a change");
            change.steps
        };
        let class = Step::Class {
            bucket: BACKUP.to_owned(),
            class: "COLDLINE".to_owned(),
        };
        assert_eq!(steps(stored("US-CENTRAL1", "COLDLINE")), Ok(vec![class]));
        let refused = "a bucket cannot leave its location, US-CENTRAL1".to_owned();
        assert_eq!(steps(stored("US", "NEARLINE")), Err(refused));
    }

    #[test]
    fn no_bucket_gets_a_writer_through_a_pool_of_somebody_elses() {
        let wanted = Wanted {
            stored: stored("US-CENTRAL1", "NEARLINE"),
            writer: writer(),
        };
        let wanted = [(BACKUP.to_owned(), wanted)].into();
        let steps = |pool: Found<State>| {
            let changes = plan(&wanted, &[(POOL.to_owned(), pool)].into());
            let steps = changes.into_iter().map(|change| change.steps);
            steps.collect::<Vec<_>>()
        };
        assert_eq!(steps(Found::theirs(State::Pool)), [Err(FOREIGN.to_owned())]);
        let ours = steps(Found::ours(State::Pool));
        assert!(matches!(ours.as_slice(), [Ok(steps)] if steps.len() == 3));
    }

    #[test]
    fn a_provider_that_admits_more_than_its_writer_is_not_as_wanted() {
        let mut provider = body(BACKUP, &writer()).expect("the provider");
        assert_eq!(admitted(&provider), Some((BACKUP.to_owned(), writer())));
        provider["attributeCondition"] = json!("true");
        let (_, admits) = admitted(&provider).expect("a provider of a bucket");
        assert_ne!(admits, writer());
    }

    #[test]
    fn a_grant_replaces_the_pools_subjects_and_keeps_every_other_member() {
        let ours = "principal://iam.googleapis.com/projects/1/pool/subject/";
        let (user, old) = ("user:user@example.org", format!("{ours}old"));
        let owner = json!({ "role": "roles/storage.legacyBucketOwner", "members": ["projectOwner:project"] });
        let policy = json!({
            "etag": "CAE=",
            "bindings": [owner, { "role": ROLE, "members": [user, old] }],
        });
        let subjects: BTreeSet<String> = ["new".to_owned()].into();
        let after = grant(policy, ours, &subjects);
        let expected = json!({
            "etag": "CAE=",
            "bindings": [
                owner,
                { "role": ROLE, "members": [user] },
                { "role": ROLE, "members": [format!("{ours}new")] },
            ],
        });
        assert_eq!(after, expected);
        assert_eq!(granted(&after, ours), subjects);
    }
}
