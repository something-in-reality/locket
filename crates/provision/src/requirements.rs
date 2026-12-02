//! [`Requirements`]: what a host of the locket requires of the accounts, as its system states it,
//! and the resources they derive ([`Declaration::with_requirements`]).
//!
//! A name or a record's name resolves to the declared Cloudflare zone that contains it, the
//! longest; a record a host derives is marked as the host's by its comment
//! ([`cloudflare::mark`]). A name derives an address record of the cloud host's external address,
//! whose IP address is known once Compute reserves it ([`Address`]). Validation names both
//! sources of a conflict: a file of a zone, `accounts/cloudflare/<zone>/<group>.toml`, or a host.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;

use identity::Name;
use serde::Deserialize;
use serde_json::Value as Json;

use crate::ACCOUNTS;
use crate::cloudflare::{self, COMMENT, COMMENT_LENGTH, Directory};
use crate::declaration::{Declaration, File, Owner};
use crate::dns::{Domain, Record, Type};
use crate::error::{Error, Result};
use crate::google_cloud::{self, Port};
use crate::http::Failure;
use crate::kind::Kind as _;
use crate::plan::{Fields, Held, Unresolved};
use crate::resend::Sender;
use crate::resource::{Kind, Provider, Resource};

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
    pub dns: BTreeMap<Domain, Vec<Record>>,
    /// The ports `networking.firewall` admits, which a cloud host's firewall rule admits.
    pub ports: BTreeSet<Port>,
    /// The Resend domains the host sends from, `locket.resend`.
    pub resend: BTreeMap<Domain, Sender>,
}

/// What declares a record of a zone: a file of the zone, by its path, or a host.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source<'a> {
    /// `accounts/cloudflare/<zone>/<group>.toml`.
    File(String),
    /// A host of the locket.
    Host(&'a Name),
}

impl fmt::Display for Source<'_> {
    /// Writes the file's path or `host <name>`, quoted.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::File(path) => write!(f, "`{path}`"),
            Source::Host(host) => write!(f, "host `{host}`"),
        }
    }
}

/// A record of a zone, with what declares it.
struct Claim<'a> {
    zone: &'a str,
    kind: cloudflare::Kind,
    source: Source<'a>,
}

/// An address record a host's name derives: of the cloud host's external address `at`, whose IP
/// address Compute assigns, at `name` in `zone`, marked by `mark`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Address {
    zone: String,
    name: Domain,
    mark: String,
    at: Resource,
}

impl Address {
    /// Returns the record, declared, and its fields, as `held` holds its address: an A record of
    /// an IPv4 address, an AAAA record of an IPv6 one; or, keyed without its content, why it is
    /// not known: the address is not held yet, or its project's read failed.
    pub(crate) fn resolve(&self, held: &Held) -> (Resource, Fields<Json>, Option<Unresolved>) {
        let fields = Fields::from([(String::from(COMMENT), Json::from(self.mark.clone()))]);
        let resource = |r#type: Type, content: Option<String>| Resource {
            account: self.zone.clone(),
            kind: Kind::Cloudflare(cloudflare::Kind::DnsRecord {
                r#type: r#type.to_string(),
                name: self.name.to_string(),
                content,
            }),
        };
        let unknown = |why: &Failure| {
            Unresolved::Failed(Failure::Refused(format!(
                "its address is unknown: {} unread: {}",
                self.at,
                why.message()
            )))
        };
        let unread = || Failure::Refused(String::from("not read"));
        let listing = match held.get(&Provider::GoogleCloud) {
            Some(Ok(projects)) => match projects.get(&self.at.account) {
                Some(Ok(listing)) => Ok(listing),
                Some(Err(failure)) => Err(failure.clone()),
                None => Err(unread()),
            },
            Some(Err(failure)) => Err(failure.clone()),
            None => Err(unread()),
        };
        let listing = listing.and_then(|listing| {
            match listing
                .failed
                .iter()
                .find(|(kind, _)| *kind == self.at.kind)
            {
                Some((_, failure)) => Err(failure.clone()),
                None => Ok(listing),
            }
        });
        let listing = match listing {
            Ok(listing) => listing,
            Err(failure) => return (resource(Type::A, None), fields, Some(unknown(&failure))),
        };
        let address = listing
            .listed
            .iter()
            .find(|listed| listed.kind == self.at.kind)
            .and_then(|listed| {
                listed
                    .fields
                    .get("address")?
                    .as_str()?
                    .parse::<IpAddr>()
                    .ok()
            });
        match address {
            Some(IpAddr::V4(address)) => {
                (resource(Type::A, Some(address.to_string())), fields, None)
            }
            Some(IpAddr::V6(address)) => (
                resource(Type::Aaaa, Some(address.to_string())),
                fields,
                None,
            ),
            None => {
                let awaits = Unresolved::Awaits(self.at.clone());
                (resource(Type::A, None), fields, Some(awaits))
            }
        }
    }
}

impl Declaration {
    /// Returns the declaration with the resources the hosts of `locket` derive from `required`,
    /// what each requires: each record of a host's `dns` and each Resend domain's records, in the
    /// zone that contains it, marked as the host's, and an address record of each of its
    /// `names`, resolved as the plan reads its cloud host's address. A zone's client then reads
    /// the records `locket` marks. Follows [`Declaration::with_hosts`], which gives the cloud
    /// hosts.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when a name is in no declared zone or is not of a cloud host; a record
    /// is one Cloudflare refuses; two sources declare one record, two hosts one name, or a host
    /// one record twice; a name holds an A, AAAA or CNAME record of another source; or a host's
    /// mark is longer than Cloudflare holds.
    pub fn with_requirements(
        mut self,
        locket: &google_cloud::Locket,
        required: &BTreeMap<Name, Requirements>,
    ) -> Result<Declaration> {
        let zones: Vec<(&str, &cloudflare::Zone)> = self
            .accounts
            .iter()
            .filter_map(|((_, account), file)| match file {
                File::Cloudflare(Directory::Zone(zone)) => Some((account.as_str(), zone)),
                _ => None,
            })
            .collect();
        let cloud: BTreeMap<&str, (&str, google_cloud::Kind)> = self
            .accounts
            .iter()
            .filter_map(|((_, project), file)| match file {
                File::GoogleCloud(google_cloud::Project {
                    locket: Some((_, hosts)),
                }) => Some((project, hosts)),
                _ => None,
            })
            .flat_map(|(project, hosts)| {
                hosts
                    .iter()
                    .map(move |host| (host.name.as_str(), (project.as_str(), host.address())))
            })
            .collect();
        let zone = |name: &Domain| {
            zones
                .iter()
                .map(|(zone, _)| *zone)
                .filter(|zone| name.within(zone))
                .max_by_key(|zone| zone.len())
        };
        let mut claims: Vec<Claim<'_>> = zones
            .iter()
            .flat_map(|(zone, declared)| {
                declared.records.iter().map(move |(group, record)| Claim {
                    zone,
                    kind: record.resource().0,
                    source: Source::File(format!("{ACCOUNTS}/cloudflare/{zone}/{group}.toml")),
                })
            })
            .collect();
        let mut derived = Vec::new();
        for (host, requirements) in required {
            let mark = cloudflare::mark(&locket.id, host.as_str());
            if mark.chars().count() > COMMENT_LENGTH {
                return Err(Error::declared(format!(
                    "host name `{host}` too long to mark its records: `{mark}` is over \
                     Cloudflare's {COMMENT_LENGTH} characters"
                )));
            }
            for (base, records) in &requirements.dns {
                let zone = zone(base).ok_or_else(|| outside(host, "record", base))?;
                for record in records {
                    let name = base.join(record.name.as_ref());
                    let declared = cloudflare::Record::derived(
                        record.r#type,
                        &name,
                        record.content.clone(),
                        record.priority,
                    );
                    declared.validate(zone).map_err(|reason| {
                        Error::declared(format!("record of host `{host}`: {reason}"))
                    })?;
                    let (kind, mut fields) = declared.resource();
                    fields.insert(String::from(COMMENT), Json::from(mark.clone()));
                    let claim = Claim {
                        zone,
                        kind,
                        source: Source::Host(host),
                    };
                    claimed(&claims, &claim)?;
                    derived.push((zone, claim.kind.clone(), fields));
                    claims.push(claim);
                }
            }
        }
        let mut named: BTreeMap<&Domain, &Name> = BTreeMap::new();
        let mut addresses = Vec::new();
        for (host, requirements) in required {
            for name in &requirements.names {
                let zone = zone(name).ok_or_else(|| outside(host, "name", name))?;
                let Some((project, at)) = cloud.get(host.as_str()) else {
                    return Err(Error::declared(format!(
                        "name `{name}` of host `{host}`: only a cloud host has a public address \
                         its provider reports"
                    )));
                };
                if let Some(other) = named.insert(name, host) {
                    return Err(Error::declared(format!(
                        "duplicate name `{name}`: hosts `{other}` and `{host}` name it"
                    )));
                }
                let address = claims.iter().find(|claim| {
                    let cloudflare::Kind::DnsRecord {
                        r#type, name: at, ..
                    } = &claim.kind
                    else {
                        return false;
                    };
                    claim.zone == zone
                        && at == name.as_str()
                        && ["A", "AAAA", "CNAME"].contains(&r#type.as_str())
                });
                if let Some(claim) = address {
                    return Err(Error::declared(format!(
                        "name `{name}` of host `{host}`: {} declares `{}` at it",
                        claim.source, claim.kind
                    )));
                }
                addresses.push(Address {
                    zone: zone.to_owned(),
                    name: name.clone(),
                    mark: cloudflare::mark(&locket.id, host.as_str()),
                    at: Resource {
                        account: (*project).to_owned(),
                        kind: Kind::GoogleCloud(at.clone()),
                    },
                });
            }
        }
        for (zone, kind, fields) in derived {
            let resource = Resource {
                account: zone.to_owned(),
                kind: Kind::Cloudflare(kind),
            };
            crate::declaration::insert(&mut self.resources, resource, fields)?;
        }
        self.addresses = addresses;
        self.owner = Owner::Locket(locket.id.clone());
        Ok(self)
    }
}

/// Returns the refusal of `claim` when a record of `claims` names the object it names: of
/// another source, naming both, or of its own host, naming it.
fn claimed(claims: &[Claim<'_>], claim: &Claim<'_>) -> Result<()> {
    let Some(other) = claims.iter().find(|other| {
        other.zone == claim.zone && (other.kind.names(&claim.kind) || claim.kind.names(&other.kind))
    }) else {
        return Ok(());
    };
    let record = Resource {
        account: claim.zone.to_owned(),
        kind: Kind::Cloudflare(claim.kind.clone()),
    };
    Err(Error::declared(if other.source == claim.source {
        format!(
            "duplicate record `{record}`: {} declares it twice",
            claim.source
        )
    } else {
        format!(
            "duplicate record `{record}`: {} and {} declare it",
            other.source, claim.source
        )
    }))
}

/// Returns the refusal of `name`, a `what` of `host` in no declared zone.
fn outside(host: &Name, what: &str, name: &Domain) -> Error {
    Error::declared(format!(
        "{what} `{name}` of host `{host}` is in no zone: declare the zone that holds it as \
         `{ACCOUNTS}/cloudflare/<zone>/`"
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::Source;
    use crate::fixtures::{PROJECT, dev, given};
    use crate::plan::{Change, Listed, Listing};

    // The value a NixOS system's `locket.requirements.accounts` evaluates to reads as typed
    // requirements: a record without a name or priority holds them null, and each port of the
    // firewall is `<port>[-<port>]/<protocol>`.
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
    }

    /// The zone `example.com`, whose file `web.toml` holds an A record of `www`, and the
    /// project of the cloud hosts `mail` and `relay`, of the locket `dev`.
    fn declared() -> Declaration {
        let zone = Source {
            provider: "cloudflare",
            account: "example.com",
            default: "",
            files: BTreeMap::from([(
                "web",
                "[[records]]\ntype = \"A\"\nname = \"www.example.com\"\ncontent = \"192.0.2.1\"",
            )]),
        };
        let project = Source {
            provider: "google-cloud",
            account: PROJECT,
            default: "",
            files: BTreeMap::new(),
        };
        let mail = google_cloud::Host {
            name: String::from("mail"),
            project: String::from(PROJECT),
            zone: "us-central1-a".parse().expect("a zone"),
            machine_type: String::from("c4a-standard-4"),
            disk: 100,
            architecture: google_cloud::Architecture::Arm64,
            ports: Vec::new(),
        };
        Declaration::new([zone, project])
            .expect("the accounts")
            .with_hosts(
                &dev(),
                [
                    mail.clone(),
                    google_cloud::Host {
                        name: String::from("relay"),
                        ..mail
                    },
                ],
            )
            .expect("the cloud host")
    }

    /// Returns the requirements `value` states.
    fn required(value: Json) -> Requirements {
        let mut value = value;
        for field in ["names", "dns", "ports", "resend"] {
            if value.get(field).is_none() {
                value[field] = if field == "names" || field == "ports" {
                    json!([])
                } else {
                    json!({})
                };
            }
        }
        serde_json::from_value(value).expect("requirements")
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a host's name")
    }

    /// Returns the refusal of `required`, what each host requires, of the declaration.
    fn refused(required: &[(&str, Json)]) -> String {
        let required = required
            .iter()
            .map(|(host, value)| (name(host), self::required(value.clone())))
            .collect();
        declared()
            .with_requirements(&dev(), &required)
            .expect_err("a refusal")
            .to_string()
    }

    // A host's records join the zone that contains them, its name relative to the name listed,
    // each marked as the host's; a name is an address record of its cloud host's address once
    // Compute holds it: pending on the address before, failed while its project is unread.
    #[test]
    fn a_hosts_records_and_names_derive_marked_records() {
        let required = BTreeMap::from([(
            name("mail"),
            required(json!({
                "names": ["mail.example.com"],
                "dns": { "example.com": [
                    { "type": "MX", "content": "Mail.Example.com.", "priority": 10 },
                    { "type": "TXT", "name": "_dmarc", "content": "v=DMARC1; p=quarantine" },
                ] },
            })),
        )]);
        let declaration = declared()
            .with_requirements(&dev(), &required)
            .expect("the requirements");
        let mark = format!("locket {} mail", dev().id);
        let records: Vec<String> = declaration
            .resources()
            .iter()
            .filter(|(resource, _)| resource.kind.provider() == Provider::Cloudflare)
            .map(|(resource, fields)| format!("{resource} {}", Json::from_iter(fields.clone())))
            .collect();
        assert_eq!(
            records,
            [
                String::from("cloudflare/example.com/dns_record/A/www.example.com 192.0.2.1 {}"),
                format!(
                    "cloudflare/example.com/dns_record/MX/example.com mail.example.com \
                     {{\"comment\":\"{mark}\",\"priority\":10}}"
                ),
                format!(
                    "cloudflare/example.com/dns_record/TXT/_dmarc.example.com \
                     v=DMARC1; p=quarantine {{\"comment\":\"{mark}\"}}"
                ),
            ]
        );
        let address = Resource {
            account: String::from(PROJECT),
            kind: Kind::GoogleCloud(google_cloud::Kind::Address {
                region: String::from("us-central1"),
                host: String::from("mail"),
            }),
        };
        let zone = |listed: Vec<Listed>| (String::from("example.com"), Ok(Listing::from(listed)));
        let held = |project: Result<Listing, Failure>, records: Vec<Listed>| -> Held {
            Held::from([
                (Provider::Cloudflare, Ok(BTreeMap::from([zone(records)]))),
                (
                    Provider::GoogleCloud,
                    Ok(BTreeMap::from([(String::from(PROJECT), project)])),
                ),
            ])
        };
        let a = |content: &str, mark: &str| Listed {
            kind: Kind::Cloudflare(cloudflare::Kind::DnsRecord {
                r#type: String::from("A"),
                name: String::from("mail.example.com"),
                content: Some(content.to_owned()),
            }),
            id: String::from("r1"),
            fields: given(json!({ "content": content, "ttl": 1, "proxied": false,
                                  "comment": mark })),
        };
        let www = Listed {
            kind: Kind::Cloudflare(cloudflare::Kind::DnsRecord {
                r#type: String::from("A"),
                name: String::from("www.example.com"),
                content: Some(String::from("192.0.2.1")),
            }),
            id: String::from("w1"),
            fields: given(json!({ "content": "192.0.2.1", "ttl": 1, "proxied": false })),
        };
        let lines = |held: &Held| -> Vec<String> {
            declaration
                .plan(held)
                .entries()
                .iter()
                .filter(|entry| entry.resource.kind.provider() == Provider::Cloudflare)
                .filter(|entry| entry.change != Change::Unchanged)
                .map(|entry| {
                    let host = entry.host().unwrap_or("-");
                    format!(
                        "{} {} {} from {host}",
                        entry.resource,
                        entry.word(),
                        entry.detail()
                    )
                })
                .map(|line| line.replace(&dev().id, "<id>"))
                .collect()
        };
        let reserved = Listed {
            kind: address.kind.clone(),
            id: String::from("us-central1/dev-mail"),
            fields: given(json!({ "address": "203.0.113.7" })),
        };
        let created = held(Ok(Listing::from(vec![reserved])), vec![www.clone()]);
        assert_eq!(
            lines(&created)[0],
            "cloudflare/example.com/dns_record/A/mail.example.com new comment: locket <id> mail, \
             content: 203.0.113.7, proxied: false, ttl: 1 from mail"
        );
        let pending = held(
            Ok(Listing::default()),
            vec![www.clone(), a("192.0.2.9", &mark)],
        );
        assert_eq!(
            lines(&pending)[0],
            "cloudflare/example.com/dns_record/A/mail.example.com changes known once \
             google-cloud/acme-infra/address/us-central1/mail exists from mail"
        );
        let unread = held(
            Err(Failure::Refused(String::from("token not found"))),
            vec![www.clone(), a("192.0.2.9", &mark)],
        );
        assert_eq!(
            lines(&unread)[0],
            "cloudflare/example.com/dns_record/A/mail.example.com failed its address is unknown: \
             google-cloud/acme-infra/address/us-central1/mail unread: token not found from -"
        );

        // A record the zone holds unmarked, which a host now declares, is marked by an update.
        let mx = Listed {
            kind: Kind::Cloudflare(cloudflare::Kind::DnsRecord {
                r#type: String::from("MX"),
                name: String::from("example.com"),
                content: Some(String::from("mail.example.com")),
            }),
            id: String::from("m1"),
            fields: given(
                json!({ "content": "mail.example.com", "ttl": 1, "proxied": false,
                                  "priority": 10, "comment": null }),
            ),
        };
        let unmarked = held(Ok(Listing::default()), vec![www.clone(), mx]);
        let marking = String::from(
            "cloudflare/example.com/dns_record/MX/example.com changes comment: none -> \
             locket <id> mail from mail",
        );
        assert!(
            lines(&unmarked).contains(&marking),
            "{:?}",
            lines(&unmarked)
        );

        // Without its requirements, the host's marked record held is removed, from the host its
        // mark names, and a record of the zone's files stays.
        let removed = declared()
            .with_requirements(&dev(), &BTreeMap::new())
            .expect("no requirements")
            .plan(&held(
                Ok(Listing::default()),
                vec![www, a("192.0.2.9", &mark)],
            ));
        let removed: Vec<(String, Option<&str>)> = removed
            .entries()
            .iter()
            .filter(|entry| entry.resource.kind.provider() == Provider::Cloudflare)
            .filter(|entry| entry.change != Change::Unchanged)
            .map(|entry| (entry.resource.to_string(), entry.host()))
            .collect();
        assert_eq!(
            removed,
            [(
                String::from("cloudflare/example.com/dns_record/A/mail.example.com"),
                Some("mail")
            )]
        );
    }

    // A name or record in no declared zone, a name of a host without a public address, a name
    // two hosts name or that a record of another source holds, and a record two sources declare
    // or one host declares twice are refused, naming both.
    #[test]
    fn conflicting_requirements_are_refused_naming_both_sources() {
        let mx = json!({ "dns": { "example.com": [
            { "type": "MX", "content": "mail.example.com", "priority": 10 },
        ] } });
        for (required, named) in [
            (
                vec![("mail", json!({ "names": ["mail.example.org"] }))],
                "name `mail.example.org` of host `mail` is in no zone",
            ),
            (
                vec![("dev", json!({ "names": ["dev.example.com"] }))],
                "name `dev.example.com` of host `dev`: only a cloud host has a public address",
            ),
            (
                vec![
                    ("mail", json!({ "names": ["mail.example.com"] })),
                    ("relay", json!({ "names": ["mail.example.com"] })),
                ],
                "duplicate name `mail.example.com`",
            ),
            (
                vec![("mail", json!({ "names": ["www.example.com"] }))],
                "name `www.example.com` of host `mail`: `accounts/cloudflare/example.com/web.toml` \
                 declares `dns_record/A/www.example.com 192.0.2.1` at it",
            ),
            (
                vec![
                    ("mail", json!({ "names": ["mail.example.com"] })),
                    (
                        "dev",
                        json!({ "dns": { "mail.example.com": [
                        { "type": "CNAME", "content": "example.net" },
                    ] } }),
                    ),
                ],
                "name `mail.example.com` of host `mail`: host `dev` declares",
            ),
            (
                vec![(
                    "mail",
                    json!({ "dns": { "www.example.com": [
                    { "type": "A", "content": "192.0.2.1" },
                ] } }),
                )],
                "duplicate record `cloudflare/example.com/dns_record/A/www.example.com 192.0.2.1`: \
                 `accounts/cloudflare/example.com/web.toml` and host `mail` declare it",
            ),
            (
                vec![("dev", mx.clone()), ("mail", mx.clone())],
                "host `dev` and host `mail` declare it",
            ),
            (
                vec![(
                    "mail",
                    json!({ "dns": { "example.com": [
                    { "type": "TXT", "content": "a" }, { "type": "TXT", "content": "a" },
                ] } }),
                )],
                "host `mail` declares it twice",
            ),
        ] {
            let refusal = refused(&required);
            assert!(refusal.contains(named), "{refusal}");
        }
    }
}
