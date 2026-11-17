//! The Cloudflare declaration: `cloudflare/account.toml` and each `cloudflare/zones/<zone>.toml`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

use super::client::types;
use crate::{Error, Result, declaration};

/// The account and its zones.
#[derive(Debug)]
pub(crate) struct Declaration {
    /// The account.
    pub(super) account: Account,
    /// Each zone, by its name.
    pub(super) zones: BTreeMap<String, Zone>,
}

impl Declaration {
    /// Returns the declaration in the directory at `path`: its `account.toml` and every
    /// `zones/<zone>.toml`.
    pub(crate) fn read(path: &Path) -> Result<Self> {
        Ok(Self {
            account: declaration::read(&path.join("account.toml"))?,
            zones: declaration::read_directory(&path.join("zones"))?,
        })
    }

    /// Returns `hostnames` by the declared zone that contains each: the longest zone name that is
    /// the hostname or a suffix of it after a dot.
    pub(super) fn hostnames_by_zone<'a>(
        &'a self,
        hostnames: &'a BTreeSet<String>,
    ) -> Result<BTreeMap<&'a str, Vec<&'a str>>> {
        let mut zones: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for hostname in hostnames {
            let zone = self
                .zones
                .keys()
                .filter(|zone| {
                    hostname
                        .strip_suffix(zone.as_str())
                        .is_some_and(|label| label.is_empty() || label.ends_with('.'))
                })
                .max_by_key(|zone| zone.len())
                .ok_or_else(|| Error::Zone {
                    hostname: hostname.clone(),
                })?;
            zones.entry(zone).or_default().push(hostname);
        }
        Ok(zones)
    }
}

/// An account: `account.toml`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Account {
    /// The account's id, which cloudflared names its account tag.
    pub(super) id: String,
}

/// A zone: `zones/<zone>.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Zone {
    /// Each DNS record in the body the API creates it from, by a label.
    #[serde(default)]
    pub(super) records: BTreeMap<String, types::DnsRecordsDnsRecordPost>,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::Declaration;
    use crate::Error;
    use crate::declaration::tests::directory;

    const ACCOUNT: (&str, &str) = ("account.toml", r#"id = "0123456789abcdef0123456789abcdef""#);

    fn declaration(zones: &[&str]) -> Declaration {
        let zones: Vec<String> = zones
            .iter()
            .map(|zone| format!("zones/{zone}.toml"))
            .collect();
        let files: Vec<(&str, &str)> = [ACCOUNT]
            .into_iter()
            .chain(zones.iter().map(|zone| (zone.as_str(), "")))
            .collect();
        Declaration::read(directory(&files).path()).unwrap()
    }

    #[test]
    fn a_zone_parses_its_records_into_the_request_model() {
        let cloudflare = directory(&[
            ACCOUNT,
            (
                "zones/012.dev.toml",
                r#"
                [records.mx]
                name = "012.dev"
                type = "MX"
                content = "aspmx.l.google.com"
                priority = 1
                ttl = 3600
                "#,
            ),
        ]);
        let declaration = Declaration::read(cloudflare.path()).unwrap();
        assert_eq!(declaration.account.id, "0123456789abcdef0123456789abcdef");
        let record = &declaration.zones["012.dev"].records["mx"];
        assert_eq!(
            (record.type_.as_str(), record.content.as_str()),
            ("MX", "aspmx.l.google.com")
        );
        assert_eq!(record.extra["priority"], 1);
    }

    #[test]
    fn a_zone_with_a_field_beside_its_records_is_refused() {
        let cloudflare = directory(&[
            ACCOUNT,
            ("zones/012.dev.toml", "[settings]\nssl = \"strict\""),
        ]);
        assert!(matches!(
            Declaration::read(cloudflare.path()),
            Err(Error::Parse { path, .. }) if path.ends_with("zones/012.dev.toml")
        ));
    }

    #[test]
    fn an_account_is_required() {
        let cloudflare = directory(&[("zones/012.dev.toml", "")]);
        assert!(matches!(
            Declaration::read(cloudflare.path()),
            Err(Error::Read(error)) if error.kind() == std::io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn a_hostname_belongs_to_the_longest_zone_that_contains_it() {
        let declaration = declaration(&["example.dev", "eu.example.dev", "ample.dev"]);
        let hostnames = BTreeSet::from([
            "example.dev".to_owned(),
            "status.example.dev".to_owned(),
            "status.eu.example.dev".to_owned(),
        ]);
        let zones = declaration.hostnames_by_zone(&hostnames).unwrap();
        assert_eq!(
            zones.into_iter().collect::<Vec<_>>(),
            [
                ("eu.example.dev", vec!["status.eu.example.dev"]),
                ("example.dev", vec!["example.dev", "status.example.dev"]),
            ]
        );
    }

    #[test]
    fn a_hostname_outside_every_zone_is_refused() {
        let declaration = declaration(&["example.dev"]);
        let hostnames = BTreeSet::from(["status.example.com".to_owned()]);
        assert!(matches!(
            declaration.hostnames_by_zone(&hostnames),
            Err(Error::Zone { hostname }) if hostname == "status.example.com"
        ));
    }
}
