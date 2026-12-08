//! The R2 buckets of the account: a bucket's settings, and the plan.
//!
//! A bucket's settings are its `jurisdiction`, `default` where none is stated; its `location`,
//! the region it is made in, which Cloudflare chooses where none is stated; and the
//! `storage-class` of the objects uploaded to it, `Standard` where none is stated. Its
//! jurisdiction and location are fixed when it is made; its storage class changes.
//!
//! An R2 bucket carries no mark of the locket that made it, so a plan holds the account's
//! buckets of the names stated, and deletes none.

use std::collections::BTreeMap;

use locket::bucket::Bucket;
use locket::provider::Change;
use provider::Failure;

use crate::wire::R2Bucket;

/// The setting of a bucket's jurisdiction.
pub(crate) const JURISDICTION: &str = "jurisdiction";

/// The setting of a bucket's location.
pub(crate) const LOCATION: &str = "location";

/// The setting of the storage class of a bucket's new objects.
pub(crate) const STORAGE_CLASS: &str = "storage-class";

/// The jurisdiction of a bucket that states none.
pub(crate) const DEFAULT: &str = "default";

/// The storage class of a bucket that states none.
const STANDARD: &str = "Standard";

/// Returns `bucket` with each setting it leaves out at its default, its location in lower case.
///
/// # Errors
///
/// [`Failure::Refused`] where it states a setting R2 has none of.
pub(crate) fn stated(bucket: &Bucket) -> Result<Bucket, Failure> {
    let what = format!("bucket `{}`", bucket.name);
    provider::known(&bucket.settings, &[JURISDICTION, LOCATION, STORAGE_CLASS], &what)?;
    let mut settings = bucket.settings.clone();
    settings.entry(JURISDICTION.into()).or_insert_with(|| DEFAULT.into());
    settings.entry(STORAGE_CLASS.into()).or_insert_with(|| STANDARD.into());
    if let Some(location) = settings.get_mut(LOCATION) {
        *location = location.to_ascii_lowercase();
    }
    Ok(Bucket { name: bucket.name.clone(), settings })
}

/// Returns `held`, listed in `jurisdiction`, as a bucket.
pub(crate) fn held(held: &R2Bucket, jurisdiction: &str) -> Bucket {
    let mut settings = BTreeMap::new();
    let held_jurisdiction = held.jurisdiction.as_deref().unwrap_or(jurisdiction);
    settings.insert(JURISDICTION.into(), held_jurisdiction.to_owned());
    settings.insert(STORAGE_CLASS.into(), held.storage_class.clone().unwrap_or_else(|| STANDARD.into()));
    if let Some(location) = &held.location {
        settings.insert(LOCATION.into(), location.to_ascii_lowercase());
    }
    Bucket { name: held.name.clone(), settings }
}

/// Returns the jurisdictions the buckets `stated` are listed in: `default`, and each one names.
pub(crate) fn jurisdictions(stated: &[Bucket]) -> Vec<String> {
    let mut jurisdictions: Vec<String> = stated
        .iter()
        .filter_map(|bucket| bucket.settings.get(JURISDICTION).cloned())
        .chain([DEFAULT.to_owned()])
        .collect();
    jurisdictions.sort();
    jurisdictions.dedup();
    jurisdictions
}

/// Returns the changes that make an account that holds `held` hold `stated`, each with its
/// settings at their defaults ([`stated`]).
pub(crate) fn plan(stated: Vec<Bucket>, held: Vec<Bucket>) -> Vec<Change<Bucket>> {
    let held = held
        .into_iter()
        .filter(|held| stated.iter().any(|bucket| bucket.name == held.name))
        .collect();
    provider::diff(stated, held, |bucket| bucket.name.clone(), |held, stated| {
        provider::holds(&held.settings, &stated.settings)
    })
}

/// Returns whether `to` changes what is fixed when `from` was made: its jurisdiction or its
/// stated location.
pub(crate) fn fixed(from: &Bucket, to: &Bucket) -> bool {
    let differs = |setting: &str| to.settings.get(setting).is_some_and(|value| from.settings.get(setting) != Some(value));
    differs(JURISDICTION) || differs(LOCATION)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(name: &str, settings: &[(&str, &str)]) -> Bucket {
        let settings = settings.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect();
        Bucket { name: name.into(), settings }
    }

    #[test]
    fn a_bucket_states_its_defaults() {
        let stated = stated(&bucket("backups", &[("location", "WEUR")])).expect("a bucket");
        assert_eq!(
            stated,
            bucket("backups", &[("jurisdiction", "default"), ("location", "weur"), ("storage-class", "Standard")])
        );
        assert!(super::stated(&bucket("backups", &[("public", "true")])).is_err());
    }

    // A bucket held agrees where it holds what is stated, whatever else it holds; one of another
    // storage class is updated, one not stated is left, and one absent is created.
    #[test]
    fn a_plan_creates_and_updates_stated_buckets() {
        let held_bucket = R2Bucket {
            name: "backups".into(),
            jurisdiction: None,
            location: Some("WEUR".into()),
            storage_class: Some("Standard".into()),
        };
        let backups = held(&held_bucket, "eu");
        assert_eq!(backups.settings["jurisdiction"], "eu");
        let other = held(&R2Bucket { name: "other".into(), ..held_bucket.clone() }, "default");
        let stated_backups = stated(&bucket("backups", &[("jurisdiction", "eu")])).expect("a bucket");
        assert_eq!(plan(vec![stated_backups.clone()], vec![backups.clone(), other.clone()]), []);

        let infrequent = stated(&bucket("backups", &[("jurisdiction", "eu"), ("storage-class", "InfrequentAccess")]))
            .expect("a bucket");
        let logs = stated(&bucket("logs", &[])).expect("a bucket");
        assert_eq!(
            plan(vec![infrequent.clone(), logs.clone()], vec![backups.clone(), other]),
            [Change::Update { from: backups.clone(), to: infrequent.clone() }, Change::Create(logs)]
        );
        assert!(!fixed(&backups, &infrequent));
        assert!(fixed(&backups, &bucket("backups", &[("location", "enam")])));
    }

    #[test]
    fn buckets_are_listed_in_their_jurisdictions() {
        let stated = [bucket("a", &[("jurisdiction", "eu")]), bucket("b", &[("jurisdiction", "default")])];
        assert_eq!(jurisdictions(&stated), ["default", "eu"]);
    }
}
