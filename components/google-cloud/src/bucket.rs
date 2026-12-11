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
        owned: locket.labels(&held.labels) && !held.labels.contains_key(HOST),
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

/// Returns the body of the change of the bucket `from`, as the project holds it, to `to`: its
/// default storage class.
///
/// # Errors
///
/// [`Error::Reject`] where `to` states another location, which a bucket keeps from when it is
/// made.
pub(crate) fn change(from: &Stored, to: &Stored) -> Result<Value> {
    if from.location != to.location {
        return Err(Error::Reject(format!(
            "bucket `{}` keeps the location it was made in",
            to.name
        )));
    }
    Ok(json!({ "storageClass": to.class }))
}

/// Google's Security Token Service, which exchanges a host's token for an access token.
const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// Returns what the writer of `bucket` needs to write `stored`, the Cloud Storage bucket it is in
/// the project numbered `number`, for `locket`: its URL, the audience of the locket's pool's
/// provider ([`pool`](crate::pool)), and an `external_account` credential that exchanges the
/// token `secrets` keeps in the bucket's directory as `token`.
pub(crate) fn access(
    bucket: &Bucket,
    stored: &Stored,
    number: &str,
    locket: &Locket,
) -> BucketAccess {
    let audience = crate::pool::audience(number, locket);
    let credential = json!({
        "type": "external_account",
        "audience": audience,
        "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
        "token_url": EXCHANGE,
        "credential_source": {
            "file": format!("{}/token", bucket.directory),
            "format": { "type": "text" },
        },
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
    use std::assert_matches;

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
    fn a_bucket_changes_its_storage_class_and_keeps_its_location() {
        let changed = change(&backup("EU", "STANDARD"), &backup("EU", "NEARLINE"));
        assert_eq!(changed, Ok(json!({ "storageClass": "NEARLINE" })));
        let moved = change(&backup("EU", "STANDARD"), &backup("US", "STANDARD"));
        assert_matches!(moved, Err(Error::Reject(_)));
    }
}
