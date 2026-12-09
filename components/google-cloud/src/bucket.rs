//! A bucket as a Cloud Storage bucket: its settings, the bucket it is held as, its creation's
//! body, and the plan.
//!
//! A bucket's settings are its `location`, a region or multi-region, and the default
//! `storage-class` of its objects, `STANDARD` where none is stated, each in Cloud Storage's
//! names. Its location is fixed when it is made. It is labelled with the locket's id, and a
//! staging bucket, which is also labelled with a host, is none of the locket's buckets.

use locket::schema::provider::bucket::{Bucket, Change};
use locket::schema::{Error, Result};
use serde_json::{Value, json};

use crate::machine::{HOST, LOCKET, Locket};
use crate::wire;

/// The setting of a bucket's location.
pub(crate) const LOCATION: &str = "location";

/// The setting of a bucket's default storage class.
pub(crate) const STORAGE_CLASS: &str = "storage-class";

/// The storage class of a bucket that states none.
const STANDARD: &str = "STANDARD";

/// Returns `bucket` with its storage class at its default where it states none, and its
/// settings in upper case, as Cloud Storage writes them, in the order of their names.
///
/// # Errors
///
/// [`Error::Reject`] where it states no location, or a setting Cloud Storage has none of.
pub(crate) fn stated(bucket: &Bucket) -> Result<Bucket> {
    let what = format!("bucket `{}`", bucket.name);
    provider::known(&bucket.settings, &[LOCATION, STORAGE_CLASS], &what)?;
    let location = provider::setting(&bucket.settings, LOCATION)
        .ok_or_else(|| Error::Reject(format!("{what} states no `{LOCATION}`")))?;
    let class = provider::setting(&bucket.settings, STORAGE_CLASS).unwrap_or(STANDARD);
    Ok(Bucket {
        name: bucket.name.clone(),
        settings: settings(location, class),
    })
}

/// Returns the settings of a bucket in `location` whose storage class is `class`, in upper
/// case.
fn settings(location: &str, class: &str) -> Vec<(String, String)> {
    vec![
        (LOCATION.into(), location.to_ascii_uppercase()),
        (STORAGE_CLASS.into(), class.to_ascii_uppercase()),
    ]
}

/// Returns the bucket `held` is, where `locket` made it.
pub(crate) fn held(held: &wire::Bucket, locket: &Locket) -> Option<Bucket> {
    let ours = locket.labels(&held.labels) && !held.labels.contains_key(HOST);
    ours.then(|| Bucket {
        name: held.name.clone(),
        settings: settings(&held.location, &held.storage_class),
    })
}

/// Returns the changes that make a project, whose buckets are `buckets`, hold `stated`, each as
/// [`stated`] writes it, for `locket`.
///
/// # Errors
///
/// [`Error::Reject`] where the project holds a bucket of a stated name that the locket did not
/// make.
pub(crate) fn plan(
    stated: Vec<Bucket>,
    buckets: &[wire::Bucket],
    locket: &Locket,
) -> Result<Vec<Change>> {
    provider::unmarked(&stated, |bucket| {
        let unmarked = buckets
            .iter()
            .any(|held| held.name == bucket.name && self::held(held, locket).is_none());
        unmarked.then(|| format!("bucket `{}`", bucket.name))
    })?;
    let held = buckets
        .iter()
        .filter_map(|held| self::held(held, locket))
        .collect();
    Ok(provider::diff(
        stated,
        held,
        |bucket| bucket.name.clone(),
        |held, stated| provider::holds(&held.settings, &stated.settings),
    ))
}

/// Returns the body of the creation of `bucket`, as [`stated`] writes it, in `locket`: labelled
/// with the locket's id, its objects reached by IAM alone.
pub(crate) fn insert(bucket: &Bucket, locket: &Locket) -> Value {
    json!({
        "name": bucket.name,
        "location": provider::setting(&bucket.settings, LOCATION),
        "storageClass": provider::setting(&bucket.settings, STORAGE_CLASS),
        "labels": { LOCKET: locket.label() },
        "iamConfiguration": {
            "uniformBucketLevelAccess": { "enabled": true },
            "publicAccessPrevention": "enforced",
        },
    })
}

#[cfg(test)]
mod tests {
    use locket::schema::provider::bucket::Update;

    use super::*;

    fn bucket(name: &str, settings: &[(&str, &str)]) -> Bucket {
        let settings = settings
            .iter()
            .map(|(name, value)| ((*name).into(), (*value).into()))
            .collect();
        Bucket {
            name: name.into(),
            settings,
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

    // Only the locket's buckets are held, not its staging buckets; one of another storage class
    // is updated, one not stated deleted.
    #[test]
    fn a_plan_changes_the_lockets_buckets() {
        let (home, work) = (Locket::home().label(), Locket::work().label());
        let buckets = [
            listed("acme-backups", "EU", &[("locket", &home)]),
            listed(
                "acme-home-forge",
                "US-CENTRAL1",
                &[("locket", &home), ("locket-host", "forge")],
            ),
            listed("acme-other", "EU", &[("locket", &work)]),
        ];
        let home = Locket::home();
        let held = bucket(
            "acme-backups",
            &[("location", "EU"), ("storage-class", "STANDARD")],
        );
        let backups = stated(&bucket("acme-backups", &[("location", "eu")])).expect("a bucket");
        assert_eq!(plan(vec![backups], &buckets, &home), Ok(Vec::new()));
        let nearline = stated(&bucket(
            "acme-backups",
            &[("location", "eu"), ("storage-class", "nearline")],
        ))
        .expect("a bucket");
        assert_eq!(
            plan(vec![nearline.clone()], &buckets, &home),
            Ok(vec![Change::Update(Update {
                from: held.clone(),
                to: nearline
            })])
        );
        assert_eq!(
            plan(Vec::new(), &buckets, &home),
            Ok(vec![Change::Delete(held)])
        );
        assert!(matches!(
            stated(&bucket("acme-backups", &[])),
            Err(Error::Reject(_))
        ));
    }

    // A stated bucket the project holds without the locket's id as its label, or as a staging
    // bucket, is refused.
    #[test]
    fn a_plan_refuses_a_bucket_held_unmarked() {
        let (home, work) = (Locket::home().label(), Locket::work().label());
        let buckets = [
            listed("acme-other", "EU", &[("locket", &work)]),
            listed("acme-named", "EU", &[("locket", "home")]),
            listed(
                "acme-home-forge",
                "US-CENTRAL1",
                &[("locket", &home), ("locket-host", "forge")],
            ),
        ];
        for name in ["acme-other", "acme-named", "acme-home-forge"] {
            let stated = stated(&bucket(name, &[("location", "eu")])).expect("a bucket");
            assert!(matches!(
                plan(vec![stated], &buckets, &Locket::home()),
                Err(Error::Reject(_))
            ));
        }
    }

    #[test]
    fn a_bucket_is_made_labelled_with_the_locket_s_id_and_private() {
        let backups = stated(&bucket("acme-backups", &[("location", "eu")])).expect("a bucket");
        let body = insert(&backups, &Locket::home());
        assert_eq!(body["location"], "EU");
        assert_eq!(body["storageClass"], "STANDARD");
        assert_eq!(
            body["labels"]["locket"],
            "47pjoycnsrfmxikm95jh13y88e8qnhzu5kungjpxyepgt7a8krpy"
        );
    }
}
