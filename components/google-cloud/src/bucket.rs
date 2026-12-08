//! A bucket as a Cloud Storage bucket: its settings, the bucket it is held as, its creation's
//! body, and the plan.
//!
//! A bucket's settings are its `location`, a region or multi-region, and the default
//! `storage-class` of its objects, `STANDARD` where none is stated, each in Cloud Storage's
//! names. Its location is fixed when it is made. It is labelled with the locket, and a staging
//! bucket, which is also labelled with a host, is none of the locket's buckets.

use std::collections::BTreeMap;

use locket::bucket::Bucket;
use locket::provider::Change;
use provider::Failure;
use serde_json::{Value, json};

use crate::machine::{HOST, LOCKET};
use crate::wire;

/// The setting of a bucket's location.
pub(crate) const LOCATION: &str = "location";

/// The setting of a bucket's default storage class.
pub(crate) const STORAGE_CLASS: &str = "storage-class";

/// The storage class of a bucket that states none.
const STANDARD: &str = "STANDARD";

/// Returns `bucket` with its storage class at its default where it states none, and its
/// settings in upper case, as Cloud Storage writes them.
///
/// # Errors
///
/// [`Failure::Refused`] where it states no location, or a setting Cloud Storage has none of.
pub(crate) fn stated(bucket: &Bucket) -> Result<Bucket, Failure> {
    let what = format!("bucket `{}`", bucket.name);
    provider::known(&bucket.settings, &[LOCATION, STORAGE_CLASS], &what)?;
    if !bucket.settings.contains_key(LOCATION) {
        return Err(Failure::Refused(format!("{what} states no `{LOCATION}`")));
    }
    let mut settings: BTreeMap<String, String> =
        bucket.settings.iter().map(|(name, value)| (name.clone(), value.to_ascii_uppercase())).collect();
    settings.entry(STORAGE_CLASS.into()).or_insert_with(|| STANDARD.into());
    Ok(Bucket { name: bucket.name.clone(), settings })
}

/// Returns the bucket `held` is, where the locket `locket` made it.
pub(crate) fn held(held: &wire::Bucket, locket: &str) -> Option<Bucket> {
    let ours = held.labels.get(LOCKET).map(String::as_str) == Some(locket) && !held.labels.contains_key(HOST);
    ours.then(|| Bucket {
        name: held.name.clone(),
        settings: BTreeMap::from([
            (LOCATION.into(), held.location.to_ascii_uppercase()),
            (STORAGE_CLASS.into(), held.storage_class.clone()),
        ]),
    })
}

/// Returns the changes that make a project, whose buckets the locket made are `held`, hold
/// `stated`, each as [`stated`] writes it.
pub(crate) fn plan(stated: Vec<Bucket>, held: Vec<Bucket>) -> Vec<Change<Bucket>> {
    provider::diff(stated, held, |bucket| bucket.name.clone(), |held, stated| {
        provider::holds(&held.settings, &stated.settings)
    })
}

/// Returns the body of the creation of `bucket`, as [`stated`] writes it, in the locket
/// `locket`: its objects reached by IAM alone.
pub(crate) fn insert(bucket: &Bucket, locket: &str) -> Value {
    json!({
        "name": bucket.name,
        "location": bucket.settings[LOCATION],
        "storageClass": bucket.settings[STORAGE_CLASS],
        "labels": { LOCKET: locket },
        "iamConfiguration": {
            "uniformBucketLevelAccess": { "enabled": true },
            "publicAccessPrevention": "enforced",
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(name: &str, settings: &[(&str, &str)]) -> Bucket {
        let settings = settings.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect();
        Bucket { name: name.into(), settings }
    }

    fn listed(name: &str, location: &str, labels: &[(&str, &str)]) -> wire::Bucket {
        wire::Bucket {
            name: name.into(),
            location: location.into(),
            storage_class: "STANDARD".into(),
            labels: labels.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect(),
        }
    }

    // Only the locket's buckets are held, not its staging buckets; one of another storage class
    // is updated, one not stated deleted.
    #[test]
    fn a_plan_changes_the_lockets_buckets() {
        let backups = listed("acme-backups", "EU", &[("locket", "home")]);
        let staging = listed("acme-home-forge", "US-CENTRAL1", &[("locket", "home"), ("locket-host", "forge")]);
        let other = listed("acme-other", "EU", &[("locket", "work")]);
        let held: Vec<Bucket> = [backups, staging, other].iter().filter_map(|bucket| held(bucket, "home")).collect();
        assert_eq!(held, [bucket("acme-backups", &[("location", "EU"), ("storage-class", "STANDARD")])]);

        let stated_backups = stated(&bucket("acme-backups", &[("location", "eu")])).expect("a bucket");
        assert_eq!(plan(vec![stated_backups], held.clone()), []);
        let nearline = stated(&bucket("acme-backups", &[("location", "eu"), ("storage-class", "nearline")]))
            .expect("a bucket");
        assert_eq!(plan(vec![nearline.clone()], held.clone()), [Change::Update { from: held[0].clone(), to: nearline }]);
        assert_eq!(plan(Vec::new(), held.clone()), [Change::Delete(held[0].clone())]);
        assert!(stated(&bucket("acme-backups", &[])).is_err());
    }

    #[test]
    fn a_bucket_is_made_labelled_and_private() {
        let backups = stated(&bucket("acme-backups", &[("location", "eu")])).expect("a bucket");
        let body = insert(&backups, "home");
        assert_eq!(body["location"], "EU");
        assert_eq!(body["storageClass"], "STANDARD");
        assert_eq!(body["labels"]["locket"], "home");
    }
}
