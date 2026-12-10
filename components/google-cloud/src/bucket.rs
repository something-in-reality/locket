//! A host's bucket as a Cloud Storage bucket: its name, its location and storage class, the
//! bucket the project holds, and its creation's body.
//!
//! The bucket `<name>` of the host `<host>` is `<project>-<locket>-<host>-<name>`, in the
//! location and of the default storage class its project's file states (`buckets`), each in
//! Cloud Storage's names. Its location is fixed when it is made. It is labelled with the locket's
//! id; a staging bucket, which is also labelled with a host, is none of the locket's buckets.

use locket::schema::provider::Resource;
use locket::schema::provider::bucket::{Bucket, BucketAccess, KIND};
use locket::schema::{Error, Result};
use provider::Held;
use serde_json::{Value, json};

use crate::cost::Buckets;
use crate::machine::{HOST, LOCKET, Locket};
use crate::wire;

/// The storage class of a bucket whose project's file states none.
const STANDARD: &str = "STANDARD";

/// A Cloud Storage bucket, as stated and as held: its name, its location and its default storage
/// class, in upper case as Cloud Storage writes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stored {
    pub(crate) name: String,
    pub(crate) location: String,
    pub(crate) class: String,
}

/// Returns the bucket `bucket` is in the project `project`, for the locket `locket`, whose file
/// states `buckets`.
///
/// # Errors
///
/// [`Error::Reject`] where the project's file states no `buckets`.
pub(crate) fn stated(
    bucket: &Bucket,
    project: &str,
    locket: &Locket,
    buckets: Option<&Buckets>,
) -> Result<Stored> {
    let buckets = buckets.ok_or_else(|| {
        Error::Reject(format!(
            "the file of project `{project}` states no `buckets` for bucket `{}` of `{}`",
            bucket.name, bucket.host
        ))
    })?;
    let class = buckets.storage_class.as_deref().unwrap_or(STANDARD);
    Ok(Stored {
        name: format!("{project}-{}-{}-{}", locket.name, bucket.host, bucket.name),
        location: buckets.location.to_ascii_uppercase(),
        class: class.to_ascii_uppercase(),
    })
}

/// Returns `held`, a bucket the project holds, and whether `locket` made it: labelled with its id
/// and with no host, as a staging bucket is.
pub(crate) fn held(held: &wire::Bucket, locket: &Locket) -> Held<Stored> {
    Held {
        thing: Stored {
            name: held.name.clone(),
            location: held.location.to_ascii_uppercase(),
            class: held.storage_class.to_ascii_uppercase(),
        },
        marked: locket.labels(&held.labels) && !held.labels.contains_key(HOST),
    }
}

/// Returns `bucket` as a plan shows it: the kind `bucket`, its name, and its location and storage
/// class.
pub(crate) fn resource(bucket: &Stored) -> Resource {
    Resource {
        kind: KIND.to_owned(),
        name: bucket.name.clone(),
        state: format!(
            "location={} storage-class={}",
            bucket.location, bucket.class
        ),
    }
}

/// The provider of the locket's workload identity pool: its writers' tokens' issuer.
pub(crate) const PROVIDER: &str = "locket";

/// Google's Security Token Service, which exchanges a host's token for an access token.
const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// Returns the workload identity pool of `locket`: `locket-<name>`.
pub(crate) fn pool(locket: &Locket) -> String {
    format!("locket-{}", locket.name)
}

/// Returns what the services of `bucket`'s host need to write `stored`, the Cloud Storage bucket
/// it is in the project numbered `number`, for `locket`: its URL, the audience of the pool's
/// provider, and an `external_account` credential that exchanges the token `secrets` keeps in the
/// bucket's directory as `token`.
pub(crate) fn access(
    bucket: &Bucket,
    stored: &Stored,
    number: &str,
    locket: &Locket,
) -> BucketAccess {
    let audience = format!(
        "//iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{}/providers/{PROVIDER}",
        pool(locket)
    );
    let credential = json!({
        "type": "external_account",
        "audience": audience,
        "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
        "token_url": EXCHANGE,
        "credential_source": { "file": format!("{}/token", bucket.directory) },
    });
    BucketAccess {
        host: bucket.host.clone(),
        name: bucket.name.clone(),
        url: format!("gs://{}", stored.name),
        audience,
        environment: vec![(
            "GOOGLE_APPLICATION_CREDENTIALS".to_owned(),
            format!("{}/credential.json", bucket.directory),
        )],
        files: vec![("credential.json".to_owned(), credential.to_string())],
    }
}

/// Returns the body of the creation of `bucket` in `locket`: labelled with the locket's id, its
/// objects reached by IAM alone.
pub(crate) fn insert(bucket: &Stored, locket: &Locket) -> Value {
    json!({
        "name": bucket.name,
        "location": bucket.location,
        "storageClass": bucket.class,
        "labels": { LOCKET: locket.label() },
        "iamConfiguration": {
            "uniformBucketLevelAccess": { "enabled": true },
            "publicAccessPrevention": "enforced",
        },
    })
}

#[cfg(test)]
mod tests {
    use locket::schema::provider::{Change, Update};

    use super::*;
    use crate::project::Buckets as Kind;

    fn bucket(host: &str, name: &str) -> Bucket {
        Bucket {
            host: host.into(),
            name: name.into(),
            key: String::new(),
            directory: format!("/run/secrets/buckets/{name}"),
        }
    }

    fn listed(name: &str, location: &str, labels: &[(&str, &str)]) -> wire::Bucket {
        wire::Bucket {
            name: name.into(),
            location: location.into(),
            storage_class: "STANDARD".into(),
            labels: labels
                .iter()
                .map(|(name, value)| ((*name).into(), (*value).into()))
                .collect(),
        }
    }

    fn settings(location: &str, class: Option<&str>) -> Buckets {
        Buckets {
            location: location.into(),
            storage_class: class.map(Into::into),
        }
    }

    /// Returns the changes that make a project of `buckets` hold `stated`, for the locket `home`.
    fn plan(stated: &[Stored], buckets: &[wire::Bucket]) -> Result<Vec<Change>> {
        let home = Locket::home();
        let held = buckets.iter().map(|held| self::held(held, &home)).collect();
        provider::changes::<Kind>(stated, held)
    }

    // A bucket's services exchange the token `secrets` keeps in its directory at the audience of
    // the locket's pool, through a credential the vendor's own libraries read.
    #[test]
    fn access_names_the_bucket_the_pool_and_the_token_file() {
        let home = Locket::home();
        let stated = bucket("vm", "backup");
        let stored = Stored {
            name: "acme-home-vm-backup".into(),
            location: "EU".into(),
            class: "STANDARD".into(),
        };
        let access = access(&stated, &stored, "123", &home);
        assert_eq!(access.url, "gs://acme-home-vm-backup");
        assert_eq!(
            access.audience,
            "//iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/locket-home/providers/locket"
        );
        let (_, credential) = &access.files[0];
        let credential: Value = serde_json::from_str(credential).expect("JSON");
        assert_eq!(credential["type"], "external_account");
        assert_eq!(
            credential["credential_source"]["file"],
            "/run/secrets/buckets/backup/token"
        );
    }

    // A host's bucket is named for its project, its locket and its host; only the locket's
    // buckets are held, not its staging buckets; one of another storage class is updated, one not
    // stated deleted.
    #[test]
    fn a_plan_changes_the_lockets_buckets() {
        let (home, work) = (Locket::home().label(), Locket::work().label());
        let buckets = [
            listed("acme-home-vm-backup", "EU", &[("locket", &home)]),
            listed(
                "acme-home-forge",
                "US-CENTRAL1",
                &[("locket", &home), ("locket-host", "forge")],
            ),
            listed("acme-other", "EU", &[("locket", &work)]),
        ];
        let stated = |class: Option<&str>| {
            let backup = bucket("vm", "backup");
            let settings = settings("eu", class);
            stated(&backup, "acme", &Locket::home(), Some(&settings)).expect("a bucket")
        };
        let backup = stated(None);
        assert_eq!(backup.name, "acme-home-vm-backup");
        assert_eq!(
            plan(std::slice::from_ref(&backup), &buckets),
            Ok(Vec::new())
        );
        let nearline = stated(Some("nearline"));
        assert_eq!(
            plan(std::slice::from_ref(&nearline), &buckets),
            Ok(vec![Change::Update(Update {
                from: resource(&backup),
                to: resource(&nearline)
            })])
        );
        assert_eq!(
            plan(&[], &buckets),
            Ok(vec![Change::Delete(resource(&backup))])
        );
        let unstated = super::stated(&bucket("vm", "backup"), "acme", &Locket::home(), None);
        assert!(matches!(unstated, Err(Error::Reject(_))));
    }

    // A stated bucket the project holds without the locket's id as its label, or as a staging
    // bucket, is refused.
    #[test]
    fn a_plan_refuses_a_bucket_held_unmarked() {
        let (home, work) = (Locket::home().label(), Locket::work().label());
        let buckets = [
            listed("acme-home-vm-other", "EU", &[("locket", &work)]),
            listed("acme-home-vm-named", "EU", &[("locket", "home")]),
            listed(
                "acme-home-vm-forge",
                "US-CENTRAL1",
                &[("locket", &home), ("locket-host", "forge")],
            ),
        ];
        for name in ["other", "named", "forge"] {
            let settings = settings("eu", None);
            let stated = stated(
                &bucket("vm", name),
                "acme",
                &Locket::home(),
                Some(&settings),
            )
            .expect("a bucket");
            assert!(matches!(plan(&[stated], &buckets), Err(Error::Reject(_))));
        }
    }

    #[test]
    fn a_bucket_is_made_labelled_with_the_locket_s_id_and_private() {
        let settings = settings("eu", None);
        let backup = stated(
            &bucket("vm", "backup"),
            "acme",
            &Locket::home(),
            Some(&settings),
        )
        .expect("a bucket");
        let body = insert(&backup, &Locket::home());
        assert_eq!(body["location"], "EU");
        assert_eq!(body["storageClass"], "STANDARD");
        assert_eq!(
            body["labels"]["locket"],
            "47pjoycnsrfmxikm95jh13y88e8qnhzu5kungjpxyepgt7a8krpy"
        );
    }
}
