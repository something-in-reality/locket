//! The locket's workload identity pool in a project, and the binding of each bucket's writer to
//! the bucket. A writer exchanges its own token through the pool for access to its bucket.
//!
//! The pool is `locket-<id>`, where the locket's id in z-base-32 is truncated to the 32
//! characters Google allows in a pool's id; its description names the locket as its owner. It
//! has one OIDC provider per writer ([`provider`]), which accepts only a token from the issuer
//! named by the buckets, signed by that writer's key alone, whose subject is that writer
//! (`attributeCondition`), and maps `google.subject` to the token's subject. So one writer's key
//! cannot be exchanged for another writer's access. A bucket's writer has
//! `roles/storage.objectAdmin` on the bucket as the principal of its subject in the pool. The
//! pool is declared while the project contains a bucket of the locket, and its providers change
//! as the writers change. Google keeps a deleted pool or provider for 30 days, in which it creates
//! no other of the same id, so a pool or a writer's provider added again in that time is
//! undeleted.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use aws_lc_rs::digest;
use backon::{BackoffBuilder as _, ConstantBuilder};

use http::Method;
use infrastructure::{Found, Kind};
use locket::schema;
use locket::schema::provider::Resource;
use locket::schema::provider::bucket::Bucket;
use serde_json::{Value, json};

use crate::bucket::Stored;
use crate::client::STORAGE;
use crate::error::{Error, Result};
use crate::machine::Locket;
use crate::project::Project;
use crate::wire::{Longrunning, Providers};

/// The kind of the pool, as a plan names it.
pub(crate) const POOL: &str = "pool";

/// The kind of a writer's binding to its bucket, as a plan names it.
pub(crate) const BINDING: &str = "binding";

/// The role a writer has on its bucket.
const ROLE: &str = "roles/storage.objectAdmin";

/// Workload Identity Federation's API.
const IAM: &str = "https://iam.googleapis.com/v1/";

/// The maximum number of characters in a pool's id.
const LONGEST: usize = 32;

/// Returns the id of the workload identity pool of `locket`: `locket-` followed by the locket's
/// id in z-base-32, truncated to [`LONGEST`] characters.
pub(crate) fn id(locket: &Locket) -> String {
    let mut id = format!("locket-{}", locket.label());
    id.truncate(LONGEST);
    id
}

/// The characters of a provider's id after its prefix `w-`: the start of the SHA-256 of the
/// writer's subject in hexadecimal.
const HASHED: usize = LONGEST - 2;

/// Returns the id of the provider of the writer `subject` in the pool: `w-` followed by the start
/// of the SHA-256 of the subject in hexadecimal, [`LONGEST`] characters in all.
pub(crate) fn provider(subject: &str) -> String {
    let hash = digest::digest(&digest::SHA256, subject.as_bytes());
    let hex: String = hash
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("w-{}", &hex[..HASHED])
}

/// Returns the condition under which the provider of the writer `subject` admits a token: that
/// the token's subject is the writer.
fn condition(subject: &str) -> String {
    format!("assertion.sub == '{subject}'")
}

/// Returns the audience of the provider of the writer `subject` in the pool of `locket`, in the
/// project numbered `number`.
pub(crate) fn audience(number: &str, locket: &Locket, subject: &str) -> String {
    format!(
        "//iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{}/providers/{}",
        id(locket),
        provider(subject)
    )
}

/// The locket's pool, as declared or as it exists: its id, and its providers by id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pool {
    pub(crate) id: String,
    pub(crate) providers: BTreeMap<String, Provider>,
}

/// A provider in the pool: the issuer whose tokens it accepts, the condition on their claims, and
/// its keys, each JWK by its `kid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Provider {
    pub(crate) issuer: String,
    pub(crate) condition: Option<String>,
    pub(crate) keys: BTreeMap<String, String>,
}

/// Returns the pool that `buckets` require for `locket`, with a provider for each of their
/// writers, or no pool if `buckets` is empty.
///
/// # Errors
///
/// Returns [`Error::Issuers`] if the buckets name more than one issuer, [`Error::Jwk`] if a
/// bucket's key is not a JWK, and [`Error::Kid`] if it has no `kid`.
pub(crate) fn configured(buckets: &[Bucket], locket: &Locket) -> Result<Vec<Pool>> {
    let Some(first) = buckets.first() else {
        return Ok(Vec::new());
    };
    if let Some(other) = buckets.iter().find(|bucket| bucket.issuer != first.issuer) {
        return Err(Error::Issuers {
            first: first.issuer.clone(),
            other: other.issuer.clone(),
        });
    }
    let writers = buckets.iter().flat_map(|bucket| &bucket.writers);
    let providers = writers.map(|writer| {
        let declared = Provider {
            issuer: first.issuer.clone(),
            condition: Some(condition(&writer.subject)),
            keys: BTreeMap::from([(kid(&writer.key)?, writer.key.clone())]),
        };
        Ok((provider(&writer.subject), declared))
    });
    Ok(vec![Pool {
        id: id(locket),
        providers: providers.collect::<Result<_>>()?,
    }])
}

/// Returns the `kid` of the JWK `key`.
fn kid(key: &str) -> Result<String> {
    let value: Value = serde_json::from_str(key).map_err(Error::Jwk)?;
    value["kid"].as_str().map(str::to_owned).ok_or(Error::Kid)
}

/// A writer's binding to its bucket, as declared or as it exists: the bucket in Cloud Storage and
/// the writer's subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Binding {
    pub(crate) bucket: String,
    pub(crate) subject: String,
}

/// Returns the binding of each writer of each of `buckets` to the matching Cloud Storage bucket
/// in `stored`.
pub(crate) fn bindings(buckets: &[Bucket], stored: &[Stored]) -> Vec<Binding> {
    let pairs = buckets.iter().zip(stored);
    let bound = pairs.flat_map(|(bucket, stored)| {
        bucket.writers.iter().map(|writer| Binding {
            bucket: stored.name.clone(),
            subject: writer.subject.clone(),
        })
    });
    bound.collect()
}

/// Returns the principal of `subject` in the pool of `locket` in the project numbered `number`.
fn principal(number: &str, locket: &Locket, subject: &str) -> String {
    format!(
        "principal://iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{}/subject/{subject}",
        id(locket)
    )
}

/// Returns the URL of the locket's pool in `project`.
fn pool_url(project: &Project) -> String {
    format!(
        "{IAM}projects/{}/locations/global/workloadIdentityPools/{}",
        project.client().project(),
        id(project.locket())
    )
}

/// Returns the URL of the provider `id` of the pool in `project`.
fn provider_url(project: &Project, id: &str) -> String {
    format!("{}/providers/{id}", pool_url(project))
}

/// Returns the request body of `provider`.
fn provider_body(provider: &Provider) -> Value {
    let keys: Vec<Value> = (provider.keys.values())
        .filter_map(|key| serde_json::from_str(key).ok())
        .collect();
    json!({
        "oidc": {
            "issuerUri": provider.issuer,
            "jwksJson": json!({ "keys": keys }).to_string(),
        },
        "attributeMapping": { "google.subject": "assertion.sub" },
        "attributeCondition": provider.condition,
    })
}

/// Returns the provider that Google's `listed` describes, with its id.
fn listed_provider(listed: &Value) -> Option<(String, Provider)> {
    let (_, id) = listed["name"].as_str()?.rsplit_once('/')?;
    let oidc = &listed["oidc"];
    let jwks: Value = oidc["jwksJson"]
        .as_str()
        .and_then(|jwks| serde_json::from_str(jwks).ok())
        .unwrap_or_default();
    let keys = (jwks["keys"].as_array().into_iter().flatten())
        .filter_map(|key| Some((key["kid"].as_str()?.to_owned(), key.to_string())))
        .collect();
    let provider = Provider {
        issuer: oidc["issuerUri"].as_str().unwrap_or_default().to_owned(),
        condition: listed["attributeCondition"].as_str().map(str::to_owned),
        keys,
    };
    Some((id.to_owned(), provider))
}

/// Returns the providers of the pool of `project` by id, and the ids of its deleted providers,
/// reading their list page by page.
async fn providers(project: &Project) -> Result<(BTreeMap<String, Provider>, BTreeSet<String>)> {
    let url = format!("{}/providers?showDeleted=true", pool_url(project));
    let listed = project.client().pages(&url, |page: Providers| {
        (page.workload_identity_pool_providers, page.next_page_token)
    });
    let listed = listed.await?;
    let (deleted, providers): (Vec<&Value>, Vec<&Value>) = listed
        .iter()
        .partition(|provider| provider["state"] == "DELETED");
    let deleted = (deleted.into_iter())
        .filter_map(listed_provider)
        .map(|(id, _)| id)
        .collect();
    let providers = providers.into_iter().filter_map(listed_provider).collect();
    Ok((providers, deleted))
}

/// Adds `provider` as `id` to the pool of `project`. A provider of `deleted`, which Google keeps
/// for 30 days after its deletion and creates no other provider of the same id meanwhile, is
/// undeleted and then given `provider`'s configuration; any other is created.
async fn add_provider(
    project: &Project,
    deleted: &Deleted,
    id: &str,
    provider: &Provider,
) -> Result<()> {
    if deleted.providers.contains(id) {
        let url = format!("{}:undelete", provider_url(project, id));
        let operation = project.client().call(Method::POST, &url, None).await?;
        done(project, operation).await?;
        return patch_provider(project, id, provider).await;
    }
    let url = format!(
        "{}/providers?workloadIdentityPoolProviderId={id}",
        pool_url(project)
    );
    let body = provider_body(provider);
    let operation = project
        .client()
        .call(Method::POST, &url, Some(&body))
        .await?;
    done(project, operation).await
}

/// Gives the provider `id` of the pool of `project` the configuration of `provider`.
async fn patch_provider(project: &Project, id: &str, provider: &Provider) -> Result<()> {
    let url = format!(
        "{}?updateMask=oidc.issuerUri,oidc.jwksJson,attributeCondition",
        provider_url(project, id)
    );
    let body = provider_body(provider);
    let operation = project
        .client()
        .call(Method::PATCH, &url, Some(&body))
        .await?;
    done(project, operation).await
}

/// The waits between two polls of an operation of Workload Identity Federation's API: two
/// seconds, ninety times. An operation that has not finished then is [`Error::Unfinished`].
const POLLS: ConstantBuilder = ConstantBuilder::new()
    .with_delay(Duration::from_secs(2))
    .with_max_times(90);

/// Waits for `operation`, an operation of Workload Identity Federation's API, to finish.
///
/// # Errors
///
/// Returns [`Error::Operation`] with the error reported by the finished operation, and
/// [`Error::Unfinished`] if it has not finished after [`POLLS`].
async fn done(project: &Project, mut operation: Longrunning) -> Result<()> {
    let mut polls = POLLS.build();
    while !operation.done {
        let wait = polls
            .next()
            .ok_or_else(|| Error::Unfinished(operation.name.clone()))?;
        locket::sleep(wait).await;
        let url = format!("{IAM}{}", operation.name);
        operation = project.client().call(Method::GET, &url, None).await?;
    }
    operation
        .error
        .map_or(Ok(()), |status| Err(Error::Operation(status.message)))
}

/// What the listing found deleted, which Google keeps for 30 days and restores only by
/// undeleting it: the locket's pool, and the ids of the pool's deleted providers
/// ([`add_provider`]).
#[derive(Debug, Default)]
pub(crate) struct Deleted {
    /// Whether the locket's pool is deleted and carries the locket's owner text.
    pool: bool,
    /// The ids of the pool's deleted providers.
    providers: BTreeSet<String>,
}

/// The locket's workload identity pool in the project, with its provider.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pools;

impl Kind for Pools {
    type Account = Project;
    type Configured = Pool;
    type Existing = Pool;
    type Content = ();
    type Listed = Deleted;

    fn resource(pool: &Pool) -> Resource {
        let providers: Vec<String> = (pool.providers.iter())
            .map(|(id, provider)| {
                let kids: Vec<&str> = provider.keys.keys().map(String::as_str).collect();
                let condition = provider.condition.as_deref().unwrap_or("none");
                format!(
                    "{id}: issuer={} condition={condition} keys={}",
                    provider.issuer,
                    kids.join(",")
                )
            })
            .collect();
        Resource {
            kind: POOL.to_owned(),
            name: pool.id.clone(),
            state: providers.join("; "),
        }
    }

    /// Lists the locket's pool with its providers. A deleted pool is listed as no pool, and
    /// recorded as deleted if it carries the locket's owner text.
    async fn list(project: &Project, _: &[Pool]) -> schema::Result<(Vec<Found<Pool>>, Deleted)> {
        let found: Option<Value> = project.client().find(&pool_url(project)).await?;
        let Some(found) = found else {
            return Ok((Vec::new(), Deleted::default()));
        };
        let owned = project.locket().marks(found["description"].as_str());
        if found["state"] == "DELETED" {
            let deleted = Deleted {
                pool: owned,
                providers: BTreeSet::new(),
            };
            return Ok((Vec::new(), deleted));
        }
        let (providers, deleted) = providers(project).await?;
        let pool = Pool {
            id: id(project.locket()),
            providers,
        };
        let deleted = Deleted {
            pool: false,
            providers: deleted,
        };
        Ok((vec![Found { thing: pool, owned }], deleted))
    }

    /// Creates `pool` with its providers. A pool that `deleted` records as deleted is undeleted
    /// instead, and its providers, as they exist once it is undeleted, are changed to `pool`'s.
    async fn create(
        project: &Project,
        deleted: &Deleted,
        pool: &Pool,
        (): (),
    ) -> schema::Result<()> {
        if deleted.pool {
            let url = format!("{}:undelete", pool_url(project));
            let operation = project.client().call(Method::POST, &url, None).await?;
            done(project, operation).await?;
            let (providers, deleted) = providers(project).await?;
            let undeleted = Pool {
                id: pool.id.clone(),
                providers,
            };
            let deleted = Deleted {
                pool: false,
                providers: deleted,
            };
            return Pools::update(project, &deleted, &undeleted, pool).await;
        }
        let url = format!(
            "{IAM}projects/{}/locations/global/workloadIdentityPools?workloadIdentityPoolId={}",
            project.client().project(),
            pool.id
        );
        let body = json!({ "description": project.locket().owner() });
        let operation = project
            .client()
            .call(Method::POST, &url, Some(&body))
            .await?;
        done(project, operation).await?;
        for (id, provider) in &pool.providers {
            add_provider(project, deleted, id, provider).await?;
        }
        Ok(())
    }

    async fn update(
        project: &Project,
        deleted: &Deleted,
        from: &Pool,
        to: &Pool,
    ) -> schema::Result<()> {
        let existing: BTreeSet<&String> = from.providers.keys().collect();
        for id in existing
            .iter()
            .filter(|id| !to.providers.contains_key(**id))
        {
            project.client().remove(&provider_url(project, id)).await?;
        }
        for (id, provider) in &to.providers {
            match from.providers.get(id) {
                None => add_provider(project, deleted, id, provider).await?,
                Some(existing) if existing != provider => {
                    patch_provider(project, id, provider).await?;
                }
                Some(_) => {}
            }
        }
        Ok(())
    }

    async fn delete(project: &Project, _: &Deleted, _: &Pool) -> schema::Result<()> {
        Ok(project.client().remove(&pool_url(project)).await?)
    }
}

/// The bindings in the project of each bucket's writer to its bucket.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bindings;

impl Bindings {
    /// Returns the policy of `bucket`, or `None` if the project has no bucket with that name.
    async fn policy(project: &Project, bucket: &str) -> Result<Option<Value>> {
        project
            .client()
            .find(&format!("{STORAGE}b/{bucket}/iam"))
            .await
    }

    /// Updates the policy of `bucket` so that `member` has [`ROLE`] if `granted` is true, and does
    /// not have it otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unbucketed`] if the project has no bucket `bucket` yet.
    async fn bind(project: &Project, bucket: &str, member: &str, granted: bool) -> Result<()> {
        let mut policy =
            Bindings::policy(project, bucket)
                .await?
                .ok_or_else(|| Error::Unbucketed {
                    bucket: bucket.to_owned(),
                })?;
        let bindings = policy["bindings"].as_array().cloned().unwrap_or_default();
        let mut bindings: Vec<Value> = bindings
            .into_iter()
            .map(|mut binding| {
                if binding["role"] == ROLE {
                    let members = binding["members"].as_array().cloned().unwrap_or_default();
                    let members: Vec<Value> = members
                        .into_iter()
                        .filter(|other| other != member)
                        .collect();
                    binding["members"] = Value::Array(members);
                }
                binding
            })
            .collect();
        if granted {
            bindings.push(json!({ "role": ROLE, "members": [member] }));
        }
        policy["bindings"] = Value::Array(bindings);
        let url = format!("{STORAGE}b/{bucket}/iam");
        let _: Value = project
            .client()
            .call(Method::PUT, &url, Some(&policy))
            .await?;
        Ok(())
    }
}

impl Kind for Bindings {
    type Account = Project;
    type Configured = Binding;
    type Existing = Binding;
    type Content = ();
    type Listed = ();

    fn resource(binding: &Binding) -> Resource {
        Resource {
            kind: BINDING.to_owned(),
            name: format!("{} {}", binding.bucket, binding.subject),
            state: ROLE.to_owned(),
        }
    }

    /// Lists the bindings of the buckets named in `configured`. The project's number is requested
    /// only if `configured` names at least one bucket.
    async fn list(
        project: &Project,
        configured: &[Binding],
    ) -> schema::Result<(Vec<Found<Binding>>, ())> {
        let mut buckets: Vec<&str> = configured
            .iter()
            .map(|binding| binding.bucket.as_str())
            .collect();
        buckets.dedup();
        if buckets.is_empty() {
            return Ok((Vec::new(), ()));
        }
        let number = project.number().await?;
        let prefix = principal(&number, project.locket(), "");
        let mut found = Vec::new();
        for bucket in buckets {
            let Some(policy) = Bindings::policy(project, bucket).await? else {
                continue;
            };
            let bindings = policy["bindings"].as_array().cloned().unwrap_or_default();
            let members = bindings
                .iter()
                .filter(|binding| binding["role"] == ROLE)
                .flat_map(|binding| binding["members"].as_array().cloned().unwrap_or_default());
            found.extend(members.filter_map(|member| {
                let subject = member.as_str()?.strip_prefix(&prefix)?;
                Some(Found::owned(Binding {
                    bucket: bucket.to_owned(),
                    subject: subject.to_owned(),
                }))
            }));
        }
        Ok((found, ()))
    }

    async fn create(project: &Project, (): &(), binding: &Binding, (): ()) -> schema::Result<()> {
        let number = project.number().await?;
        let member = principal(&number, project.locket(), &binding.subject);
        Ok(Bindings::bind(project, &binding.bucket, &member, true).await?)
    }

    async fn update(project: &Project, (): &(), _: &Binding, to: &Binding) -> schema::Result<()> {
        Bindings::create(project, &(), to, ()).await
    }

    async fn delete(project: &Project, (): &(), binding: &Binding) -> schema::Result<()> {
        let number = project.number().await?;
        let member = principal(&number, project.locket(), &binding.subject);
        if Bindings::policy(project, &binding.bucket).await?.is_some() {
            Bindings::bind(project, &binding.bucket, &member, false).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::identity::{Root, Seed};
    use locket::schema::provider::bucket::{BucketHost, Writer};

    use super::*;

    /// Returns the bucket `backup` of `host`, written by `writers`.
    fn backup(host: &str, writers: Vec<Writer>) -> Bucket {
        Bucket {
            host: Some(BucketHost {
                name: host.to_owned(),
                directory: "/run/buckets/backup".to_owned(),
            }),
            name: "backup".to_owned(),
            writers,
            issuer: "https://relay.example.org".to_owned(),
        }
    }

    // The kernel issues a component a token for any audience; what the token reaches is decided
    // here, by the subject the writer's binding names.
    #[test]
    fn a_writer_is_bound_as_the_principal_of_its_tokens_subject() {
        let root = Seed::<Root>::from_hex(&"11".repeat(32)).expect("64 hex characters");
        let locket = Locket {
            name: "test".to_owned(),
            id: root.child(&"test".parse().expect("a locket's name")).id(),
        };
        let writer = Writer {
            subject: "component:nixos@forge".to_owned(),
            key: "{}".to_owned(),
        };
        let bucket = backup("forge", vec![writer]);
        let stored = Stored {
            name: "acme-test-forge-backup".to_owned(),
            location: "EU".to_owned(),
            class: "STANDARD".to_owned(),
        };
        let [binding] = <[Binding; 1]>::try_from(bindings(&[bucket], &[stored]))
            .expect("one binding for one bucket");
        assert_eq!(binding.subject, "component:nixos@forge");
        let pool = format!("locket-{}", locket.label())[..32].to_owned();
        let member = format!(
            "principal://iam.googleapis.com/projects/123456789/locations/global/workloadIdentityPools/{pool}/subject/component:nixos@forge"
        );
        assert_eq!(principal("123456789", &locket, &binding.subject), member);
    }

    #[test]
    fn each_writer_has_a_provider_with_its_key_alone_that_admits_only_its_subject() {
        let root = Seed::<Root>::from_hex(&"11".repeat(32)).expect("64 hex characters");
        let locket = Locket {
            name: "test".to_owned(),
            id: root.child(&"test".parse().expect("a locket's name")).id(),
        };
        let bucket = |host: &str| {
            let writer = Writer {
                subject: format!("component:nixos@{host}"),
                key: json!({ "kty": "EC", "kid": host }).to_string(),
            };
            backup(host, vec![writer])
        };
        let [pool] = <[Pool; 1]>::try_from(
            configured(&[bucket("forge"), bucket("vm")], &locket).expect("a pool"),
        )
        .expect("one pool");
        for host in ["forge", "vm"] {
            let writer = format!("component:nixos@{host}");
            let declared = &pool.providers[&provider(&writer)];
            let kids: Vec<&str> = declared.keys.keys().map(String::as_str).collect();
            assert_eq!(kids, [host]);
            assert_eq!(
                declared.condition,
                Some(format!("assertion.sub == '{writer}'"))
            );
        }
        assert_eq!(pool.providers.len(), 2);
    }

    #[test]
    fn a_providers_id_is_a_valid_id_of_the_writer() {
        let id = provider("component:nixos@forge");
        assert_eq!(id.len(), LONGEST);
        assert!(id.starts_with("w-"));
        assert!(
            id.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        );
        assert_ne!(id, provider("component:nixos@vm"));
    }
}
