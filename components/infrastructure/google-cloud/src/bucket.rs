//! A host's bucket as a Cloud Storage bucket: its name, location and storage class, the existing
//! bucket in the project, and the request body that creates it.
//!
//! The bucket `<name>` of the host `<host>` is `<project>-<locket>-<host>-<name>`, and the
//! locket's bucket `<name>` is `<project>-<locket>-<name>`, in the location and with the default
//! storage class configured in the project's settings (`buckets`),
//! both written as Cloud Storage names them. Its location is fixed when it is created. It is
//! labelled with the locket's id; a staging bucket, which is also labelled with a host, is not one
//! of the locket's buckets.

use infrastructure::Found;
use locket::schema::provider::Resource;
use locket::schema::provider::bucket::{Bucket, BucketAccess, KIND, Writer};
use serde_json::{Value, json};

use crate::account::Buckets;
use crate::error::{Error, Result};
use crate::machine::{HOST, LOCKET, Locket};
use crate::wire;

/// The storage class of a bucket if the project's settings do not configure one.
const STANDARD: &str = "STANDARD";

/// A Cloud Storage bucket, as configured or as it exists: its name, location and default storage
/// class, in upper case as Cloud Storage writes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stored {
    pub(crate) name: String,
    pub(crate) location: String,
    pub(crate) class: String,
}

/// Returns the Cloud Storage bucket for `bucket` in the project `project`, for the locket
/// `locket`, where the project's settings `buckets` configure it.
///
/// # Errors
///
/// Returns [`Error::NoBuckets`] if the project's settings have no `buckets`.
pub(crate) fn configured(
    bucket: &Bucket,
    project: &str,
    locket: &Locket,
    buckets: Option<&Buckets>,
) -> Result<Stored> {
    let buckets = buckets.ok_or_else(|| Error::NoBuckets {
        project: project.to_owned(),
        bucket: bucket.name.clone(),
    })?;
    let class = buckets.storage_class.as_deref().unwrap_or(STANDARD);
    let name = match &bucket.host {
        Some(host) => format!("{project}-{}-{}-{}", locket.name, host.name, bucket.name),
        None => format!("{project}-{}-{}", locket.name, bucket.name),
    };
    Ok(Stored {
        name,
        location: buckets.location.to_ascii_uppercase(),
        class: class.to_ascii_uppercase(),
    })
}

/// Returns `listed`, a bucket that exists in the project, and whether `locket` created it: whether
/// it is labelled with the locket's id and has no host label, as a staging bucket has.
pub(crate) fn found(listed: &wire::Bucket, locket: &Locket) -> Found<Stored> {
    Found {
        thing: Stored {
            name: listed.name.clone(),
            location: listed.location.to_ascii_uppercase(),
            class: listed.storage_class.to_ascii_uppercase(),
        },
        owned: locket.labels(&listed.labels) && !listed.labels.contains_key(HOST),
    }
}

/// Returns `bucket` as a plan shows it: the kind `bucket`, its name, its location and its storage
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

/// Returns the request body that changes the bucket `from`, as it exists in the project, to `to`.
/// Only the default storage class changes.
///
/// # Errors
///
/// Returns [`Error::Relocate`] if `to` has a different location. A bucket's location is fixed
/// when it is created.
pub(crate) fn change(from: &Stored, to: &Stored) -> Result<Value> {
    if from.location != to.location {
        return Err(Error::Relocate {
            bucket: to.name.clone(),
            from: from.location.clone(),
            to: to.location.clone(),
        });
    }
    Ok(json!({ "storageClass": to.class }))
}

/// Google's Security Token Service, which exchanges a host's token for an access token.
const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// Returns the access that `writer`, a writer of `bucket`, needs to write `stored`, the Cloud
/// Storage bucket for it in the project numbered `number`, for `locket`. This is the bucket's URL
/// and the audience of the writer's own provider in the locket's pool ([`pool`](crate::pool)),
/// and for a host's bucket, an `external_account` credential that exchanges the token that
/// `nixos` stores in the bucket's directory as `token`.
pub(crate) fn access(
    bucket: &Bucket,
    writer: &Writer,
    stored: &Stored,
    number: &str,
    locket: &Locket,
) -> BucketAccess {
    let audience = crate::pool::audience(number, locket, &writer.subject);
    let mut access = BucketAccess {
        host: bucket.host.as_ref().map(|host| host.name.clone()),
        name: bucket.name.clone(),
        writer: writer.subject.clone(),
        url: format!("gs://{}", stored.name),
        audience,
        environment: Vec::new(),
        files: Vec::new(),
    };
    if let Some(host) = &bucket.host {
        let credential = json!({
            "type": "external_account",
            "audience": access.audience,
            "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
            "token_url": EXCHANGE,
            "credential_source": {
                "file": format!("{}/token", host.directory),
                "format": { "type": "text" },
            },
        });
        let path = format!("{}/credential.json", host.directory);
        access.environment = vec![("GOOGLE_APPLICATION_CREDENTIALS".to_owned(), path)];
        access.files = vec![("credential.json".to_owned(), credential.to_string())];
    }
    access
}

/// Returns the request body that creates `bucket` in `locket`. The bucket is labelled with the
/// locket's id, and its objects are accessible only through IAM.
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
    use std::assert_matches;

    use locket::schema::identity::{Root, Seed};
    use locket::schema::provider::bucket::BucketHost;

    use super::*;

    /// Returns the bucket `backup` of the host `forge` in `location`, of the storage class
    /// `class`.
    fn backup(location: &str, class: &str) -> Stored {
        Stored {
            name: "acme-test-forge-backup".to_owned(),
            location: location.to_owned(),
            class: class.to_owned(),
        }
    }

    #[test]
    fn a_buckets_access_is_a_federated_credential_with_no_stored_key() {
        let root = Seed::<Root>::from_hex(&"11".repeat(32)).expect("64 hex characters");
        let locket = Locket {
            name: "test".to_owned(),
            id: root.child(&"test".parse().expect("a locket's name")).id(),
        };
        let writer = Writer {
            subject: "component:nixos@forge".to_owned(),
            key: "{}".to_owned(),
        };
        let bucket = Bucket {
            host: Some(BucketHost {
                name: "forge".to_owned(),
                directory: "/run/buckets/backup".to_owned(),
            }),
            name: "backup".to_owned(),
            writers: vec![writer.clone()],
            issuer: "https://relay.example.org".to_owned(),
        };
        let stored = backup("EU", "STANDARD");
        let access = access(&bucket, &writer, &stored, "123456789", &locket);
        let pool = format!("locket-{}", locket.label())[..32].to_owned();
        let audience = format!(
            "//iam.googleapis.com/projects/123456789/locations/global/workloadIdentityPools/{pool}/providers/{}",
            crate::pool::provider("component:nixos@forge")
        );
        let credential = json!({
            "type": "external_account",
            "audience": audience,
            "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
            "token_url": "https://sts.googleapis.com/v1/token",
            "credential_source": {
                "file": "/run/buckets/backup/token",
                "format": { "type": "text" },
            },
        });
        let written = BucketAccess {
            host: Some("forge".to_owned()),
            name: "backup".to_owned(),
            writer: "component:nixos@forge".to_owned(),
            url: "gs://acme-test-forge-backup".to_owned(),
            audience,
            environment: vec![(
                "GOOGLE_APPLICATION_CREDENTIALS".to_owned(),
                "/run/buckets/backup/credential.json".to_owned(),
            )],
            files: vec![("credential.json".to_owned(), credential.to_string())],
        };
        assert_eq!(access, written);
    }

    #[test]
    fn each_writer_of_the_lockets_bucket_has_its_own_audience_and_no_files() {
        let root = Seed::<Root>::from_hex(&"11".repeat(32)).expect("64 hex characters");
        let locket = Locket {
            name: "test".to_owned(),
            id: root.child(&"test".parse().expect("a locket's name")).id(),
        };
        let writer = |host: &str| Writer {
            subject: format!("component:database@{host}"),
            key: "{}".to_owned(),
        };
        let bucket = Bucket {
            host: None,
            name: "bodies".to_owned(),
            writers: vec![writer("cloud"), writer("vm")],
            issuer: "https://relay.example.org".to_owned(),
        };
        let stored = Stored {
            name: "acme-test-bodies".to_owned(),
            location: "EU".to_owned(),
            class: "STANDARD".to_owned(),
        };
        let accessed = (bucket.writers.iter())
            .map(|writer| access(&bucket, writer, &stored, "123456789", &locket));
        let accessed: Vec<(String, usize)> = accessed
            .map(|access| {
                (
                    access.audience,
                    access.environment.len() + access.files.len(),
                )
            })
            .collect();
        let audience = |host: &str| {
            let subject = format!("component:database@{host}");
            (crate::pool::audience("123456789", &locket, &subject), 0)
        };
        assert_eq!(accessed, [audience("cloud"), audience("vm")]);
    }

    #[test]
    fn a_bucket_changes_its_storage_class_in_place() {
        let changed = change(&backup("EU", "STANDARD"), &backup("EU", "NEARLINE"));
        let changed = changed.expect("a change of storage class");
        assert_eq!(changed, json!({ "storageClass": "NEARLINE" }));
    }

    #[test]
    fn a_bucket_keeps_its_location() {
        let moved = change(&backup("EU", "STANDARD"), &backup("US", "STANDARD"));
        assert_matches!(moved, Err(Error::Relocate { .. }));
    }
}
