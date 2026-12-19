//! The locket's workload identity pool in a project, and the binding of each bucket's writer to
//! the bucket. A writer exchanges its own token through the pool for access to its bucket.
//!
//! The pool is `locket-<id>`, where the locket's id in z-base-32 is truncated to the 32
//! characters Google allows in a pool's id; its description names the locket as its owner. Its
//! only OIDC provider, `locket`, accepts tokens from the issuer named by the buckets, each signed
//! by a key in the writers' JWKS, and maps `google.subject` to the token's subject. A bucket's
//! writer has `roles/storage.objectAdmin` on the bucket as the principal of its subject in the
//! pool. The pool is declared while the project contains a bucket of the locket, and its keys
//! change as the writers change.

use std::collections::BTreeMap;
use std::time::Duration;

use backon::{BackoffBuilder as _, ConstantBuilder};

use http::Method;
use infrastructure::{Held, Kind};
use locket::schema;
use locket::schema::provider::Resource;
use locket::schema::provider::bucket::Bucket;
use serde_json::{Value, json};

use crate::bucket::Stored;
use crate::client::STORAGE;
use crate::error::{Error, Result};
use crate::machine::Locket;
use crate::project::Project;
use crate::wire::Longrunning;

/// The kind of the pool, as a plan names it.
pub(crate) const POOL: &str = "pool";

/// The kind of a writer's binding to its bucket, as a plan names it.
pub(crate) const BINDING: &str = "binding";

/// The name of the pool's provider, which represents the issuer of the writers' tokens.
pub(crate) const PROVIDER: &str = "locket";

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

/// Returns the audience of the pool's provider in the project numbered `number`.
pub(crate) fn audience(number: &str, locket: &Locket) -> String {
    format!(
        "//iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{}/providers/{PROVIDER}",
        id(locket)
    )
}

/// The locket's pool, as declared or as it exists: its id, the issuer of its provider, and the
/// keys of its provider, each JWK keyed by its `kid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pool {
    pub(crate) id: String,
    pub(crate) issuer: String,
    pub(crate) keys: BTreeMap<String, String>,
}

/// Returns the pool that `buckets` require for `locket`, or no pool if `buckets` is empty.
///
/// # Errors
///
/// Returns [`Error::Issuers`] if the buckets name more than one issuer, [`Error::Jwk`] if a
/// bucket's key is not a JWK, and [`Error::Kid`] if it has no `kid`.
pub(crate) fn stated(buckets: &[Bucket], locket: &Locket) -> Result<Vec<Pool>> {
    let Some(first) = buckets.first() else {
        return Ok(Vec::new());
    };
    if let Some(other) = buckets.iter().find(|bucket| bucket.issuer != first.issuer) {
        return Err(Error::Issuers {
            first: first.issuer.clone(),
            other: other.issuer.clone(),
        });
    }
    let keys = buckets
        .iter()
        .map(|bucket| Ok((kid(&bucket.key)?, bucket.key.clone())))
        .collect::<Result<_>>()?;
    Ok(vec![Pool {
        id: id(locket),
        issuer: first.issuer.clone(),
        keys,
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

/// Returns the binding of the writer of each of `buckets` to the matching Cloud Storage bucket in
/// `stored`.
pub(crate) fn bindings(buckets: &[Bucket], stored: &[Stored]) -> Vec<Binding> {
    let pairs = buckets.iter().zip(stored);
    pairs
        .map(|(bucket, stored)| Binding {
            bucket: stored.name.clone(),
            subject: bucket.writer.clone(),
        })
        .collect()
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

/// Returns the URL of the pool's provider in `project`.
fn provider_url(project: &Project) -> String {
    format!("{}/providers/{PROVIDER}", pool_url(project))
}

/// Returns the request body of the provider of `pool`.
fn provider_body(pool: &Pool) -> Value {
    let keys: Vec<Value> = pool
        .keys
        .values()
        .filter_map(|key| serde_json::from_str(key).ok())
        .collect();
    json!({
        "oidc": {
            "issuerUri": pool.issuer,
            "jwksJson": json!({ "keys": keys }).to_string(),
        },
        "attributeMapping": { "google.subject": "assertion.sub" },
    })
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

/// The locket's workload identity pool in the project, with its provider.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pools;

impl Kind for Pools {
    type Account = Project;
    type Resource = Pool;
    type Content = ();
    type Listed = ();

    fn resource(pool: &Pool) -> Resource {
        let kids: Vec<&str> = pool.keys.keys().map(String::as_str).collect();
        Resource {
            kind: POOL.to_owned(),
            name: pool.id.clone(),
            state: Some(format!("issuer={} keys={}", pool.issuer, kids.join(","))),
        }
    }

    async fn list(project: &Project, _: &[Pool]) -> schema::Result<(Vec<Held<Pool>>, ())> {
        let found: Option<Value> = project.client().find(&pool_url(project)).await?;
        let Some(found) = found.filter(|found| found["state"] != "DELETED") else {
            return Ok((Vec::new(), ()));
        };
        let owned = found["description"].as_str() == Some(project.locket().owner().as_str());
        let provider: Option<Value> = project.client().find(&provider_url(project)).await?;
        let oidc = provider.as_ref().map(|provider| &provider["oidc"]);
        let issuer = oidc
            .and_then(|oidc| oidc["issuerUri"].as_str())
            .unwrap_or_default()
            .to_owned();
        let jwks: Value = oidc
            .and_then(|oidc| oidc["jwksJson"].as_str())
            .and_then(|jwks| serde_json::from_str(jwks).ok())
            .unwrap_or_default();
        let keys = jwks["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|key| Some((key["kid"].as_str()?.to_owned(), key.to_string())))
            .collect();
        Ok((
            vec![Held {
                thing: Pool {
                    id: id(project.locket()),
                    issuer,
                    keys,
                },
                owned,
            }],
            (),
        ))
    }

    async fn create(project: &Project, (): &(), pool: &Pool, (): ()) -> schema::Result<Pool> {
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
        let url = format!(
            "{}/providers?workloadIdentityPoolProviderId={PROVIDER}",
            pool_url(project)
        );
        let operation = project
            .client()
            .call(Method::POST, &url, Some(&provider_body(pool)))
            .await?;
        done(project, operation).await?;
        Ok(pool.clone())
    }

    async fn update(project: &Project, (): &(), _: &Pool, to: &Pool) -> schema::Result<Pool> {
        let url = format!(
            "{}?updateMask=oidc.issuerUri,oidc.jwksJson",
            provider_url(project)
        );
        let operation = project
            .client()
            .call(Method::PATCH, &url, Some(&provider_body(to)))
            .await?;
        done(project, operation).await?;
        Ok(to.clone())
    }

    async fn delete(project: &Project, (): &(), _: &Pool) -> schema::Result<()> {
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

    /// Updates the policy of `bucket` so that `member` has [`ROLE`] if `held` is true, and does
    /// not have it otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unbucketed`] if the project has no bucket `bucket` yet.
    async fn bind(project: &Project, bucket: &str, member: &str, held: bool) -> Result<()> {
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
        if held {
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
    type Resource = Binding;
    type Content = ();
    type Listed = ();

    fn resource(binding: &Binding) -> Resource {
        Resource {
            kind: BINDING.to_owned(),
            name: format!("{} {}", binding.bucket, binding.subject),
            state: Some(ROLE.to_owned()),
        }
    }

    /// Lists the bindings of the buckets named in `stated`. The project's number is requested
    /// only if `stated` names at least one bucket.
    async fn list(
        project: &Project,
        stated: &[Binding],
    ) -> schema::Result<(Vec<Held<Binding>>, ())> {
        let mut buckets: Vec<&str> = stated
            .iter()
            .map(|binding| binding.bucket.as_str())
            .collect();
        buckets.dedup();
        if buckets.is_empty() {
            return Ok((Vec::new(), ()));
        }
        let number = project.number().await?;
        let prefix = principal(&number, project.locket(), "");
        let mut held = Vec::new();
        for bucket in buckets {
            let Some(policy) = Bindings::policy(project, bucket).await? else {
                continue;
            };
            let bindings = policy["bindings"].as_array().cloned().unwrap_or_default();
            let members = bindings
                .iter()
                .filter(|binding| binding["role"] == ROLE)
                .flat_map(|binding| binding["members"].as_array().cloned().unwrap_or_default());
            held.extend(members.filter_map(|member| {
                let subject = member.as_str()?.strip_prefix(&prefix)?;
                Some(Held::owned(Binding {
                    bucket: bucket.to_owned(),
                    subject: subject.to_owned(),
                }))
            }));
        }
        Ok((held, ()))
    }

    async fn create(
        project: &Project,
        (): &(),
        binding: &Binding,
        (): (),
    ) -> schema::Result<Binding> {
        let number = project.number().await?;
        let member = principal(&number, project.locket(), &binding.subject);
        Bindings::bind(project, &binding.bucket, &member, true).await?;
        Ok(binding.clone())
    }

    async fn update(
        project: &Project,
        (): &(),
        _: &Binding,
        to: &Binding,
    ) -> schema::Result<Binding> {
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

    use super::*;

    // The kernel issues a component a token for any audience; what the token reaches is decided
    // here, by the subject the writer's binding names.
    #[test]
    fn a_writer_is_bound_as_the_principal_of_its_tokens_subject() {
        let root = Seed::<Root>::from_hex(&"11".repeat(32)).expect("64 hex characters");
        let locket = Locket {
            name: "test".to_owned(),
            id: root.child(&"test".parse().expect("a locket's name")).id(),
        };
        let bucket = Bucket {
            host: Some("forge".to_owned()),
            name: "backup".to_owned(),
            writer: "component:nixos@forge".to_owned(),
            key: "{}".to_owned(),
            issuer: "https://relay.example.org".to_owned(),
            directory: "/run/buckets/backup".to_owned(),
        };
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
}
