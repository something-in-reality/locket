//! [`Requirements`]: what a host of the locket requires of the accounts, as its system states it.

use std::collections::{BTreeMap, BTreeSet};

use identity::Name;
use serde::Deserialize;

use crate::dns::{Domain, Records};
use crate::google_cloud::{Bucket, Port};

/// What a NixOS host requires of the accounts, as its system's `locket.requirements.accounts`
/// holds it: the names it answers to, the records the zones hold for it, the ports its firewall
/// admits, and the buckets it writes to. A darwin host requires none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    /// The names the host answers to, `locket.names`, each an address record of its public
    /// address.
    pub names: BTreeSet<Domain>,
    /// The records `locket.dns` lists, by the name each is relative to.
    pub dns: Records,
    /// The ports `networking.firewall` admits, which a cloud host's firewall rule admits.
    pub ports: BTreeSet<Port>,
    /// The buckets the host writes to, `locket.buckets`, by name.
    pub buckets: BTreeMap<Name, Bucket>,
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use serde_json::json;

    use super::*;
    use crate::dns::Type;

    // The value a NixOS system's `locket.requirements.accounts` evaluates to reads as typed
    // requirements: a record without a name or priority holds them null, each port of the
    // firewall is `<port>[-<port>]/<protocol>`, port 0 refused by name, and a bucket's interval
    // is a positive span.
    #[test]
    fn a_systems_requirements_read_as_typed() {
        let evaluated = json!({
            "names": ["mail.example.com"],
            "dns": { "example.com": [
                { "type": "MX", "name": null, "content": "mail.example.com", "priority": 10 },
                { "type": "TXT", "name": "_dmarc", "content": "v=DMARC1; p=quarantine",
                  "priority": null },
            ] },
            "ports": ["25/tcp", "443/tcp", "443-443/tcp", "23566/udp", "60000-61000/udp"],
            "buckets": { "backup": { "project": "acme-infra", "every": "1d" } },
        });
        let read: Requirements = serde_json::from_value(evaluated).expect("requirements");
        let ports: Vec<String> = read.ports.iter().map(ToString::to_string).collect();
        assert_eq!(ports, ["25/tcp", "443/tcp", "23566/udp", "60000-61000/udp"]);
        let zone: Domain = "example.com".parse().expect("a name");
        assert_eq!(read.dns[&zone][0].r#type, Type::Mx);
        assert_eq!(
            read.dns[&zone][1].name.as_ref().map(Domain::as_str),
            Some("_dmarc")
        );
        let backup = &read.buckets[&"backup".parse::<Name>().expect("a name")];
        assert_eq!(backup.every, jiff::SignedDuration::from_hours(24));
        for every in ["0s", "-1d", "1 month", "daily"] {
            let refused = json!({ "names": [], "dns": {}, "ports": [],
                "buckets": { "backup": { "project": "acme-infra", "every": every } } });
            assert!(
                serde_json::from_value::<Requirements>(refused).is_err(),
                "`{every}`"
            );
        }
        assert!(
            serde_json::from_value::<Requirements>(json!({ "names": [], "dns": {},
            "ports": ["443"], "buckets": {} }))
            .is_err()
        );
        let zero = serde_json::from_value::<Requirements>(json!({ "names": [], "dns": {},
            "ports": ["0-80/tcp"], "buckets": {} }))
        .expect_err("port 0");
        expect!["invalid port `0-80/tcp`: port 0 is no port a firewall admits"]
            .assert_eq(&zero.to_string());
    }
}
