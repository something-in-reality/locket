//! [`Requirements`]: what a host of the locket requires of the accounts, as its system states it.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::dns::{Domain, Records};
use crate::google_cloud::Port;
use crate::resend::Sender;

/// What a NixOS host requires of the accounts, as its system's `locket.requirements.accounts`
/// holds it: the names it answers to, the records the zones hold for it, the ports its firewall
/// admits, and the Resend domains it sends from. A darwin host requires none.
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
    /// The Resend domains the host sends from, `locket.resend`.
    pub resend: BTreeMap<Domain, Sender>,
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use serde_json::json;

    use super::*;
    use crate::dns::Type;

    // The value a NixOS system's `locket.requirements.accounts` evaluates to reads as typed
    // requirements: a record without a name or priority holds them null, and each port of the
    // firewall is `<port>[-<port>]/<protocol>`, port 0 refused by name.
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
            "resend": { "example.com": { "region": "ap-northeast-1", "key": "resend-key" } },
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
        assert_eq!(read.resend[&zone].key.as_str(), "resend-key");
        assert!(
            serde_json::from_value::<Requirements>(json!({ "names": [], "dns": {},
            "ports": ["443"], "resend": {} }))
            .is_err()
        );
        let zero = serde_json::from_value::<Requirements>(json!({ "names": [], "dns": {},
            "ports": ["0-80/tcp"], "resend": {} }))
        .expect_err("port 0");
        expect!["invalid port `0-80/tcp`: port 0 is no port a firewall admits"]
            .assert_eq(&zero.to_string());
    }
}
