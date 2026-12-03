//! [`Requirements`]: what a host of the locket requires of the accounts, as its system states it,
//! and the resources they derive ([`Declared::with_requirements`]).
//!
//! A name or a record's name resolves to the declared Cloudflare zone that contains it, the
//! longest; a record is marked as its source's by its comment ([`mark`](crate::mark)): a host's, or
//! the locket's own modules'. A name derives an address record of the cloud host's external
//! address, whose IP address is known once Compute reserves it, and a Resend domain the records
//! Resend requires of it, known once Resend holds the domain in its region ([`Derived`]).
//! Validation names both sources of a conflict: the locket or a host.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;

use identity::Name;
use serde::Deserialize;
use serde_json::Value as Json;

use crate::ACCOUNTS;
use crate::cloudflare::{self, COMMENT, COMMENT_LENGTH, Directory};
use crate::declared::{Declared, File, Owner};
use crate::dns::{self, Content, Domain, Records, Type};
use crate::error::{Error, Result};
use crate::google_cloud::{self, Port};
use crate::http::Failure;
use crate::kind::Kind as _;
use crate::plan::{Fields, Held, Unresolved};
use crate::resend;
use crate::resend::Sender;
use crate::resource::{Kind, Provider, Resource};
use protocol::process::SecretName;

/// What a NixOS host requires of the accounts, as its system's `locket.requirements.accounts`
/// holds it: the names it answers to, the records the zones hold for it, the ports its firewall
/// admits, the Resend domains it sends from, and the buckets it writes to. A darwin host
/// requires none.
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
    /// The buckets the host writes to, `locket.buckets`, by name.
    pub buckets: BTreeMap<Name, google_cloud::Bucket>,
}

/// What states a record of a zone: the locket's own modules, by the locket's name, or a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source<'a> {
    /// The modules `[locket] modules` lists.
    Locket(&'a str),
    /// A host of the locket.
    Host(&'a Name),
}

impl fmt::Display for Source<'_> {
    /// Writes `locket <name>` or `host <name>`, the name quoted.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Locket(name) => write!(f, "locket `{name}`"),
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

/// The keys the locket's hosts name that their derived resources hold: the Resend API keys,
/// opened, each host's by the name of the secret its `locket.resend` names, and the key of each
/// domain a host's previous system sent from; the public key of each signing key a host's
/// `dkim` record names; and the public key of each host's P-256 key of a bucket it states.
#[derive(Debug, Clone, Default)]
pub struct Keys {
    /// Each Resend key a host names, by the host and the secret's name.
    pub named: BTreeMap<(Name, SecretName), resend::Key>,
    /// Each Ed25519 public key a host's DKIM record names, by the host and the key's name.
    pub dkim: BTreeMap<(Name, SecretName), [u8; 32]>,
    /// Each domain a host's previous system sent from, with the key it was managed with.
    pub previous: BTreeMap<Domain, resend::Key>,
    /// Each P-256 public key of a host's key of a bucket's name, by the host and the name.
    pub buckets: BTreeMap<(Name, Name), p256::ecdsa::VerifyingKey>,
}

/// Records of a zone whose content a host's requirement derives from what another account
/// holds, at `zone`, marked by `mark`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Derived {
    zone: String,
    mark: String,
    from: From,
}

/// What a [`Derived`] record's content is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum From {
    /// An address record at `name` of the IP address of the cloud host's external address `at`.
    Address { name: Domain, at: Resource },
    /// The records Resend requires of the domain `domain`, held as `at` in `region`.
    Resend {
        domain: Domain,
        region: resend::Region,
        at: Resource,
    },
}

impl Derived {
    /// Returns each record, declared, with its fields, as `held` holds what it derives from: an
    /// A record of an IPv4 address, an AAAA record of an IPv6 one; each record Resend requires of
    /// a domain held in its region. Otherwise each record it will be, keyed without its content,
    /// with why it is not known: what it derives from is not held yet, or its account's read
    /// failed.
    pub(crate) fn resolve(&self, held: &Held) -> Vec<(Resource, Fields<Json>, Option<Unresolved>)> {
        let fields = Fields::from([(String::from(COMMENT), Json::from(self.mark.clone()))]);
        let record = |r#type: &str, name: &Domain, content: Option<String>| Resource {
            account: self.zone.clone(),
            kind: Kind::Cloudflare(cloudflare::Kind::DnsRecord {
                r#type: r#type.to_owned(),
                name: name.to_string(),
                content,
            }),
        };
        let (at, unknown): (&Resource, Vec<Resource>) = match &self.from {
            From::Address { name, at } => (at, vec![record("A", name, None)]),
            From::Resend { domain, at, .. } => {
                let required = resend::REQUIRED.iter().map(|(r#type, name)| {
                    let name = domain.join(Some(&name.parse().expect("a label")));
                    record(&r#type.to_string(), &name, None)
                });
                (at, required.collect())
            }
        };
        let unresolved = |why: Unresolved| {
            unknown
                .iter()
                .map(|resource| (resource.clone(), fields.clone(), Some(why.clone())))
                .collect()
        };
        let listed = match listed(held, at) {
            Ok(listed) => listed,
            Err(failure) => {
                return unresolved(Unresolved::Failed(Failure::Refused(format!(
                    "unknown until {at} is read: {}",
                    failure.message()
                ))));
            }
        };
        let resolved = listed.map_or(Ok(None), |listed| match &self.from {
            From::Address { name, .. } => {
                let address = listed
                    .fields
                    .get("address")
                    .and_then(Json::as_str)
                    .and_then(|address| address.parse::<IpAddr>().ok());
                Ok(address.map(|address| {
                    let r#type = if address.is_ipv4() {
                        Type::A
                    } else {
                        Type::Aaaa
                    };
                    vec![cloudflare::Record::derived(
                        r#type,
                        name,
                        address.to_string(),
                        None,
                    )]
                }))
            }
            From::Resend { domain, region, .. } => {
                let held = listed.fields.get("region").and_then(Json::as_str);
                if held != Some(region.to_string().as_str()) {
                    return Ok(None);
                }
                let Some(records) = resend::records(listed) else {
                    return Ok(None);
                };
                records
                    .into_iter()
                    .map(|record| resend_record(domain, record))
                    .collect::<Result<Vec<_>, _>>()
                    .map(Some)
            }
        });
        let resolved = match resolved {
            Ok(resolved) => resolved,
            Err(why) => return unresolved(why),
        };
        match resolved {
            Some(records) => records
                .iter()
                .map(|record| {
                    let (kind, mut declared) = record.resource();
                    declared.extend(fields.clone());
                    let resource = Resource {
                        account: self.zone.clone(),
                        kind: Kind::Cloudflare(kind),
                    };
                    (resource, declared, None)
                })
                .collect(),
            None => unresolved(Unresolved::Awaits(at.clone())),
        }
    }
}

/// Returns the record Resend lists as `record` for `domain`, its name relative to the domain, or
/// why it is not one locket reads: a type or a name a Cloudflare record cannot hold.
fn resend_record(
    domain: &Domain,
    record: resend::Record,
) -> Result<cloudflare::Record, Unresolved> {
    let refused = |record: &resend::Record| {
        Unresolved::Failed(Failure::Refused(format!(
            "unsupported record `{} {}` Resend requires of `{domain}`",
            record.r#type, record.name
        )))
    };
    let Ok(r#type) = serde_json::from_value(Json::from(record.r#type.clone())) else {
        return Err(refused(&record));
    };
    let name = match record.name.as_str() {
        "" | "@" => domain.clone(),
        name => match name.parse::<Domain>() {
            Ok(name) if name.within(domain.as_str()) => name,
            Ok(name) => domain.join(Some(&name)),
            Err(_) => return Err(refused(&record)),
        },
    };
    Ok(cloudflare::Record::derived(
        r#type,
        &name,
        record.value,
        record.priority,
    ))
}

/// Returns what `held` lists as `at`, none when it does not list it, or why its read failed.
fn listed<'a>(
    held: &'a Held,
    at: &Resource,
) -> std::result::Result<Option<&'a crate::plan::Listed>, Failure> {
    let unread = || Failure::Refused(String::from("not read"));
    let listing = match held.get(&at.kind.provider()) {
        Some(Ok(accounts)) => match accounts.get(&at.account) {
            Some(Ok(listing)) => listing,
            Some(Err(failure)) => return Err(failure.clone()),
            None => return Err(unread()),
        },
        Some(Err(failure)) => return Err(failure.clone()),
        None => return Err(unread()),
    };
    if let Some((_, failure)) = listing.failed.iter().find(|(kind, _)| at.kind.names(kind)) {
        return Err(failure.clone());
    }
    Ok(listing
        .listed
        .iter()
        .find(|listed| at.kind.names(&listed.kind)))
}

impl Declared {
    /// Returns the declaration with the resources the locket and its hosts derive: each record
    /// `stated`, the `locket.dns` of `locket`'s own modules, marked as the locket's; and from
    /// `required`, what each host requires, each record of a host's `dns`, marked as the host's;
    /// an address record of each of its `names`, resolved as the plan reads its cloud host's
    /// address; and each Resend domain it sends from, an account managed with the key `keys`
    /// holds of it, with the records Resend requires of it, resolved as the plan reads the
    /// domain; and each bucket it writes to, with its service account, in the project the bucket
    /// names. Each record is in the zone that contains it. A domain of `keys.previous` no host
    /// states is an account that declares nothing. A zone's client then reads the records
    /// `locket` marks. Follows [`Declared::with_hosts`], which gives the cloud hosts.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when a record, a name or a Resend domain is in no declared zone, or a
    /// name is not of a cloud host; a record is one Cloudflare refuses, or the locket's states a
    /// DKIM key; two sources declare one record or one name's CNAME, two hosts one name or one
    /// Resend domain, or a source one record twice; a name holds an A, AAAA or CNAME record of
    /// another source; a host's mark is longer than Cloudflare holds; `keys` holds no key a
    /// host names; or a bucket names a project `accounts/google-cloud/` does not declare, or is
    /// refused ([`google_cloud::bucket_resources`]).
    pub fn with_requirements(
        mut self,
        locket: &google_cloud::Locket,
        stated: &Records,
        required: &BTreeMap<Name, Requirements>,
        keys: &Keys,
    ) -> Result<Declared> {
        let zones: Vec<&str> = self
            .accounts
            .iter()
            .filter_map(|((_, account), file)| match file {
                File::Cloudflare(Directory::Zone(_)) => Some(account.as_str()),
                _ => None,
            })
            .collect();
        let cloud: BTreeMap<&str, (&str, google_cloud::Kind)> = self
            .accounts
            .iter()
            .filter_map(|((_, project), file)| match file {
                File::GoogleCloud(google_cloud::Project {
                    locket: Some((_, hosts)),
                    ..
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
                .copied()
                .filter(|zone| name.within(zone))
                .max_by_key(|zone| zone.len())
        };
        let mark = |source: Source<'_>| {
            let host = match source {
                Source::Host(host) => Some(host.as_str()),
                Source::Locket(_) => None,
            };
            let mark = match host {
                Some(host) => crate::mark::host(&locket.id, host),
                None => crate::mark::locket(&locket.id),
            };
            if mark.chars().count() > COMMENT_LENGTH {
                return Err(Error::declared(format!(
                    "mark `{mark}` of {source} is over Cloudflare's {COMMENT_LENGTH} characters"
                )));
            }
            Ok(mark)
        };
        let sources = std::iter::once((Source::Locket(&locket.name), stated)).chain(
            required
                .iter()
                .map(|(host, requirements)| (Source::Host(host), &requirements.dns)),
        );
        let mut claims: Vec<Claim<'_>> = Vec::new();
        let mut derived = Vec::new();
        for (source, records) in sources {
            for (base, records) in records {
                let zone = zone(base).ok_or_else(|| outside(source, "record", base))?;
                for record in records {
                    let name = base.join(record.name.as_ref());
                    let content = match (&record.content, source) {
                        (Content::Text(text), _) => text.clone(),
                        (Content::Dkim(key), Source::Host(host)) => {
                            let public = keys.dkim.get(&(host.clone(), key.clone()));
                            dns::dkim(public.ok_or_else(|| {
                                Error::declared(format!(
                                    "DKIM key `{key}` of host `{host}` not derived"
                                ))
                            })?)
                        }
                        (Content::Dkim(key), Source::Locket(_)) => {
                            return Err(Error::declared(format!(
                                "DKIM key `{key}` of {source}'s record `{name}`: a signing key is \
                                 a host's, stated in a module the host lists"
                            )));
                        }
                    };
                    let declared = cloudflare::Record::stated(record, &name, content);
                    declared.validate(zone).map_err(|reason| {
                        Error::declared(format!("record of {source}: {reason}"))
                    })?;
                    let (kind, mut fields) = declared.resource();
                    fields.insert(String::from(COMMENT), Json::from(mark(source)?));
                    let claim = Claim { zone, kind, source };
                    claimed(&claims, &claim)?;
                    derived.push((zone, claim.kind.clone(), fields));
                    claims.push(claim);
                }
            }
        }
        let mut named: BTreeMap<&Domain, &Name> = BTreeMap::new();
        let mut derived_from = Vec::new();
        for (host, requirements) in required {
            for name in &requirements.names {
                let zone = zone(name).ok_or_else(|| outside(Source::Host(host), "name", name))?;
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
                derived_from.push(Derived {
                    zone: zone.to_owned(),
                    mark: mark(Source::Host(host))?,
                    from: From::Address {
                        name: name.clone(),
                        at: Resource {
                            account: (*project).to_owned(),
                            kind: Kind::GoogleCloud(at.clone()),
                        },
                    },
                });
            }
        }
        let mut senders: BTreeMap<&Domain, &Name> = BTreeMap::new();
        let mut files = Vec::new();
        for (host, requirements) in required {
            for (domain, sender) in &requirements.resend {
                let zone = zone(domain)
                    .ok_or_else(|| outside(Source::Host(host), "Resend domain", domain))?;
                // Resend's documentation leaves the names it lists for a subdomain's records
                // unstated, so only a zone's apex derives its records.
                if domain.as_str() != zone {
                    return Err(Error::declared(format!(
                        "unsupported Resend domain `{domain}` of host `{host}`: only a zone's \
                         apex, `{zone}`, derives the records Resend requires"
                    )));
                }
                if let Some(other) = senders.insert(domain, host) {
                    return Err(Error::declared(format!(
                        "duplicate Resend domain `{domain}`: hosts `{other}` and `{host}` send \
                         from it"
                    )));
                }
                let key = keys.named.get(&(host.clone(), sender.key.clone()));
                let key = key.ok_or_else(|| {
                    Error::declared(format!(
                        "Resend key `{}` of host `{host}` not opened",
                        sender.key
                    ))
                })?;
                let file = resend::Domain {
                    region: Some(sender.region),
                    key: key.clone(),
                };
                files.push((domain, file));
                derived_from.push(Derived {
                    zone: zone.to_owned(),
                    mark: mark(Source::Host(host))?,
                    from: From::Resend {
                        domain: domain.clone(),
                        region: sender.region,
                        at: Resource {
                            account: domain.to_string(),
                            kind: Kind::Resend(resend::Kind::Domain),
                        },
                    },
                });
            }
        }
        for (domain, key) in &keys.previous {
            if !senders.contains_key(domain) {
                let file = resend::Domain {
                    region: None,
                    key: key.clone(),
                };
                files.push((domain, file));
            }
        }
        for (zone, kind, fields) in derived {
            let resource = Resource {
                account: zone.to_owned(),
                kind: Kind::Cloudflare(kind),
            };
            crate::declared::insert(&mut self.resources, resource, fields)?;
        }
        let mut buckets: BTreeMap<&str, Vec<(&Name, &Name, &google_cloud::Bucket)>> =
            BTreeMap::new();
        for (host, requirements) in required {
            for (name, bucket) in &requirements.buckets {
                let stated = buckets.entry(bucket.project.as_str()).or_default();
                stated.push((host, name, bucket));
            }
        }
        for (project, stated) in buckets {
            let account = (Provider::GoogleCloud, project.to_owned());
            let Some(File::GoogleCloud(file)) = self.accounts.get_mut(&account) else {
                let (host, name, _) = stated[0];
                return Err(Error::declared(format!(
                    "unknown project `{project}` of bucket `{name}` of host `{host}`: declare it \
                     as `{ACCOUNTS}/google-cloud/{project}.toml`"
                )));
            };
            let hosts = file
                .locket
                .as_ref()
                .map_or(&[][..], |(_, hosts)| hosts.as_slice());
            let mut named = Vec::new();
            for (host, name, _) in &stated {
                let key = keys.buckets.get(&((*host).clone(), (*name).clone()));
                let key = key.ok_or_else(|| {
                    Error::declared(format!(
                        "key of bucket `{name}` of host `{host}` not derived"
                    ))
                })?;
                named.push((host.as_str(), name.as_str(), key));
            }
            let resources =
                google_cloud::bucket_resources(locket, project, file.number, hosts, named)?;
            file.buckets = stated
                .iter()
                .map(|(host, name, bucket)| {
                    ((host.to_string(), name.to_string()), (*bucket).clone())
                })
                .collect();
            for (kind, fields) in resources {
                let resource = Resource {
                    account: project.to_owned(),
                    kind: Kind::GoogleCloud(kind),
                };
                crate::declared::insert(&mut self.resources, resource, fields)?;
            }
        }
        for (domain, file) in files {
            self.with_sender(domain, file)?;
        }
        self.derived = derived_from;
        self.owner = Owner::Locket(locket.id.clone());
        Ok(self)
    }

    /// Declares the Resend domain `domain` as `file` states it, an account with its resources.
    pub(crate) fn with_sender(&mut self, domain: &Domain, file: resend::Domain) -> Result<()> {
        let account = domain.to_string();
        for (kind, fields) in file.resources() {
            let resource = Resource {
                account: account.clone(),
                kind: Kind::Resend(kind),
            };
            crate::declared::insert(&mut self.resources, resource, fields)?;
        }
        self.accounts
            .insert((Provider::Resend, account), File::Resend(file));
        Ok(())
    }
}

/// Returns the refusal of `claim` when a record of `claims` names the object it names, or is
/// the CNAME at its name when it is one: of another source, naming both, or of its own source,
/// naming it.
fn claimed(claims: &[Claim<'_>], claim: &Claim<'_>) -> Result<()> {
    fn cname(kind: &cloudflare::Kind) -> Option<&String> {
        match kind {
            cloudflare::Kind::DnsRecord { r#type, name, .. } if r#type == "CNAME" => Some(name),
            _ => None,
        }
    }
    let Some(other) = claims.iter().find(|other| {
        other.zone == claim.zone
            && (other.kind.names(&claim.kind)
                || claim.kind.names(&other.kind)
                || cname(&other.kind).is_some_and(|name| cname(&claim.kind) == Some(name)))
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

/// Returns the refusal of `name`, a `what` of `source` in no declared zone.
fn outside(source: Source<'_>, what: &str, name: &Domain) -> Error {
    Error::declared(format!(
        "{what} `{name}` of {source} is in no zone: declare the zone that holds it as \
         `{ACCOUNTS}/cloudflare/<zone>.toml`"
    ))
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use serde_json::json;

    use super::*;
    use crate::Source;
    use crate::fixtures::{PROJECT, dev, given};
    use crate::plan::{Change, Listed, Listing, Origin};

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
        assert_eq!(read.resend[&zone].key.as_str(), "resend-key");
        let backup = &read.buckets[&name("backup")];
        assert_eq!(backup.every, jiff::SignedDuration::from_hours(24));
        for every in ["0s", "-1d", "1 month", "daily"] {
            let refused = json!({ "names": [], "dns": {}, "ports": [], "resend": {},
                "buckets": { "backup": { "project": "acme-infra", "every": every } } });
            assert!(
                serde_json::from_value::<Requirements>(refused).is_err(),
                "`{every}`"
            );
        }
        assert!(
            serde_json::from_value::<Requirements>(json!({ "names": [], "dns": {},
            "ports": ["443"], "resend": {}, "buckets": {} }))
            .is_err()
        );
        let zero = serde_json::from_value::<Requirements>(json!({ "names": [], "dns": {},
            "ports": ["0-80/tcp"], "resend": {}, "buckets": {} }))
        .expect_err("port 0");
        expect!["invalid port `0-80/tcp`: port 0 is no port a firewall admits"]
            .assert_eq(&zero.to_string());
    }

    /// The records the locket `dev` states: an A record of `www.example.com`.
    fn stated() -> Records {
        serde_json::from_value(json!({ "www.example.com": [
            { "type": "A", "content": "192.0.2.1" },
        ] }))
        .expect("the locket's records")
    }

    /// The zone `example.com` and the project of the cloud hosts `mail` and `relay`, of the
    /// locket `dev`.
    fn declared() -> Declared {
        let zone = Source {
            provider: "cloudflare",
            account: "example.com",
            text: "",
        };
        let project = Source {
            provider: "google-cloud",
            account: PROJECT,
            text: "number = 123456789012",
        };
        let mail = google_cloud::Host {
            name: String::from("mail"),
            project: String::from(PROJECT),
            zone: "us-central1-a".parse().expect("a zone"),
            machine_type: String::from("c4a-standard-4"),
            disk: 100,
            architecture: google_cloud::Architecture::Arm64,
            ports: Vec::new(),
            store: false,
            snapshots: None,
            restore: None,
        };
        Declared::new([zone, project])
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
        for field in ["names", "dns", "ports", "resend", "buckets"] {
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
            .with_requirements(&dev(), &stated(), &required, &Keys::default())
            .expect_err("a refusal")
            .to_string()
    }

    // A host's records join the zone that contains them, its name relative to the name listed,
    // each marked as the host's, a DKIM record holding the public key of the signing key it names;
    // a name is an address record of its cloud host's address once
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
                    { "type": "TXT", "name": "mail._domainkey", "dkim": "dkim" },
                ] },
            })),
        )]);
        let keys = Keys {
            dkim: BTreeMap::from([((name("mail"), "dkim".parse().expect("a name")), [0; 32])]),
            ..Keys::default()
        };
        let declaration = declared()
            .with_requirements(&dev(), &stated(), &required, &keys)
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
                format!(
                    "cloudflare/example.com/dns_record/A/www.example.com 192.0.2.1 \
                     {{\"comment\":\"locket {}\"}}",
                    dev().id
                ),
                format!(
                    "cloudflare/example.com/dns_record/MX/example.com mail.example.com \
                     {{\"comment\":\"{mark}\",\"priority\":10}}"
                ),
                format!(
                    "cloudflare/example.com/dns_record/TXT/_dmarc.example.com \
                     v=DMARC1; p=quarantine {{\"comment\":\"{mark}\"}}"
                ),
                format!(
                    "cloudflare/example.com/dns_record/TXT/mail._domainkey.example.com \
                     v=DKIM1; k=ed25519; p=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA= \
                     {{\"comment\":\"{mark}\"}}"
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
            fields: given(json!({ "content": "192.0.2.1", "ttl": 1, "proxied": false,
                                  "comment": format!("locket {}", dev().id) })),
        };
        let lines = |held: &Held| -> Vec<String> {
            declaration
                .plan(held)
                .entries()
                .iter()
                .filter(|entry| entry.resource.kind.provider() == Provider::Cloudflare)
                .filter(|entry| entry.change != Change::Unchanged)
                .map(|entry| {
                    let host = entry
                        .origin()
                        .map_or(String::from("-"), |origin| origin.to_string());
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
            "cloudflare/example.com/dns_record/A/mail.example.com failed unknown until \
             google-cloud/acme-infra/address/us-central1/mail is read: token not found from -"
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
        // mark names, and a record the locket states stays.
        let removed = declared()
            .with_requirements(&dev(), &stated(), &BTreeMap::new(), &Keys::default())
            .expect("no requirements")
            .plan(&held(
                Ok(Listing::default()),
                vec![www, a("192.0.2.9", &mark)],
            ));
        let removed: Vec<(String, Option<Origin<'_>>)> = removed
            .entries()
            .iter()
            .filter(|entry| entry.resource.kind.provider() == Provider::Cloudflare)
            .filter(|entry| entry.change != Change::Unchanged)
            .map(|entry| (entry.resource.to_string(), entry.origin()))
            .collect();
        assert_eq!(
            removed,
            [(
                String::from("cloudflare/example.com/dns_record/A/mail.example.com"),
                Some(Origin::Host("mail"))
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
                "name `www.example.com` of host `mail`: locket `dev` declares \
                 `dns_record/A/www.example.com 192.0.2.1` at it",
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
                 locket `dev` and host `mail` declare it",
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
            (
                vec![(
                    "mail",
                    json!({ "resend": { "updates.example.com": {
                    "region": "us-east-1", "key": "resend-key",
                } } }),
                )],
                "unsupported Resend domain `updates.example.com` of host `mail`: only a zone's \
                 apex, `example.com`, derives the records Resend requires",
            ),
            (
                vec![("mail-relay-in-the-region-us-central1-zone-a", mx.clone())],
                "of host `mail-relay-in-the-region-us-central1-zone-a` is over Cloudflare's 100 characters",
            ),
        ] {
            let refusal = refused(&required);
            assert!(refusal.contains(named), "{refusal}");
        }
    }

    // A record the locket states is marked as the locket's, with its TTL and proxying; held so
    // marked it is unchanged and, once nothing states it, removed from the locket. A record the
    // locket states may not hold a DKIM key, and a name holds one CNAME, whoever states each.
    #[test]
    fn the_lockets_records_are_marked_as_its_own() {
        let stated: Records = serde_json::from_value(json!({ "example.com": [
            { "type": "AAAA", "content": "100::", "proxied": true },
            { "type": "TXT", "name": "_dmarc", "content": "v=DMARC1; p=none", "ttl": 3600 },
        ] }))
        .expect("the locket's records");
        let declaration = declared()
            .with_requirements(&dev(), &stated, &BTreeMap::new(), &Keys::default())
            .expect("the locket's records");
        let mark = format!("locket {}", dev().id);
        let records: Vec<String> = declaration
            .resources()
            .iter()
            .filter(|(resource, _)| resource.kind.provider() == Provider::Cloudflare)
            .map(|(resource, fields)| format!("{resource} {}", Json::from_iter(fields.clone())))
            .map(|line| line.replace(&mark, "<mark>"))
            .collect();
        assert_eq!(
            records,
            [
                "cloudflare/example.com/dns_record/AAAA/example.com 100:: \
                 {\"comment\":\"<mark>\",\"proxied\":true}",
                "cloudflare/example.com/dns_record/TXT/_dmarc.example.com v=DMARC1; p=none \
                 {\"comment\":\"<mark>\",\"ttl\":3600}",
            ]
        );
        let aaaa = Listed {
            kind: Kind::Cloudflare(cloudflare::Kind::DnsRecord {
                r#type: String::from("AAAA"),
                name: String::from("example.com"),
                content: Some(String::from("100::")),
            }),
            id: String::from("a1"),
            fields: given(json!({ "content": "100::", "ttl": 1, "proxied": true,
                                  "comment": mark })),
        };
        let held = Held::from([(
            Provider::Cloudflare,
            Ok(BTreeMap::from([(
                String::from("example.com"),
                Ok(Listing::from(vec![aaaa])),
            )])),
        )]);
        let origins = |declaration: &Declared| -> Vec<String> {
            declaration
                .plan(&held)
                .entries()
                .iter()
                .filter(|entry| entry.resource.kind.provider() == Provider::Cloudflare)
                .filter(|entry| entry.change != Change::Unchanged)
                .map(|entry| {
                    let origin = entry.origin().expect("a marked record");
                    format!("{} {} from {origin}", entry.resource, entry.word())
                })
                .collect()
        };
        assert_eq!(
            origins(&declaration),
            ["cloudflare/example.com/dns_record/TXT/_dmarc.example.com new from the locket"]
        );
        let unstated = declared()
            .with_requirements(&dev(), &Records::new(), &BTreeMap::new(), &Keys::default())
            .expect("nothing stated");
        assert_eq!(
            origins(&unstated),
            ["cloudflare/example.com/dns_record/AAAA/example.com removed from the locket"]
        );

        for (stated, required, named) in [
            (
                json!({ "example.com": [{ "type": "TXT", "name": "mail._domainkey",
                                          "dkim": "dkim" }] }),
                json!({}),
                "DKIM key `dkim` of locket `dev`'s record `mail._domainkey.example.com`",
            ),
            (
                json!({ "send.example.com": [{ "type": "CNAME", "content": "a.example.net" }] }),
                json!({ "dns": { "send.example.com": [
                    { "type": "CNAME", "content": "b.example.net" },
                ] } }),
                "locket `dev` and host `mail` declare it",
            ),
            (
                json!({ "example.org": [{ "type": "A", "content": "192.0.2.1" }] }),
                json!({}),
                "record `example.org` of locket `dev` is in no zone",
            ),
        ] {
            let stated: Records = serde_json::from_value(stated).expect("the locket's records");
            let required = BTreeMap::from([(name("mail"), self::required(required))]);
            let refusal = declared()
                .with_requirements(&dev(), &stated, &required, &Keys::default())
                .expect_err("a refusal")
                .to_string();
            assert!(refusal.contains(named), "{refusal}");
        }
    }

    // A Resend domain a host sends from is an account managed with its key, and the zone that
    // contains it holds the records Resend requires of it, marked as the host's: pending on the
    // domain until Resend holds it in its region, then each record its read lists, or failed,
    // naming it, when one is a record locket does not read. A domain a host's previous system
    // sent from and no host states declares nothing, so it is removed.
    #[test]
    fn a_resend_domain_derives_its_account_and_records() {
        let key = |text: &str| resend::Key(secrecy::SecretString::from(text.to_owned()));
        let keys = Keys {
            named: BTreeMap::from([(
                (name("mail"), "resend-key".parse().expect("a secret's name")),
                key("re_mail"),
            )]),
            previous: BTreeMap::from([(
                "old.example.com".parse().expect("a domain"),
                key("re_old"),
            )]),
            ..Keys::default()
        };
        let required = BTreeMap::from([(
            name("mail"),
            required(json!({ "resend": { "example.com": {
                "region": "ap-northeast-1", "key": "resend-key",
            } } })),
        )]);
        let declaration = declared()
            .with_requirements(&dev(), &stated(), &required, &keys)
            .expect("the requirements");
        let accounts: Vec<String> = declaration
            .accounts
            .iter()
            .filter(|((provider, _), _)| *provider == Provider::Resend)
            .map(|((_, account), file)| match file {
                File::Resend(domain) => format!("{account} {:?}", domain.region),
                _ => unreachable!("a Resend account"),
            })
            .collect();
        assert_eq!(
            accounts,
            ["example.com Some(ApNortheast1)", "old.example.com None"]
        );
        let lines = |resend: Result<Listing, Failure>| -> Vec<String> {
            let held = Held::from([
                (
                    Provider::Cloudflare,
                    Ok(BTreeMap::from([(
                        String::from("example.com"),
                        Ok(Listing::default()),
                    )])),
                ),
                (
                    Provider::Resend,
                    Ok(BTreeMap::from([
                        (String::from("example.com"), resend),
                        (String::from("old.example.com"), Ok(Listing::default())),
                    ])),
                ),
            ]);
            declaration
                .plan(&held)
                .entries()
                .iter()
                .filter(|entry| entry.resource.kind.provider() == Provider::Cloudflare)
                .map(|entry| format!("{} {} {}", entry.resource, entry.word(), entry.detail()))
                .map(|line| line.replace(&dev().id, "<id>"))
                .collect()
        };
        assert_eq!(
            lines(Ok(Listing::default())),
            [
                "cloudflare/example.com/dns_record/A/www.example.com new comment: locket <id>, \
                 content: 192.0.2.1, proxied: false, ttl: 1",
                "cloudflare/example.com/dns_record/MX/send.example.com new known once \
                 resend/example.com/domain exists",
                "cloudflare/example.com/dns_record/TXT/resend._domainkey.example.com new known \
                 once resend/example.com/domain exists",
                "cloudflare/example.com/dns_record/TXT/send.example.com new known once \
                 resend/example.com/domain exists",
            ][..]
        );
        let domain = Listed {
            kind: Kind::Resend(resend::Kind::Domain),
            id: String::from("d-1"),
            fields: given(
                json!({ "region": "ap-northeast-1", "status": "pending", "records": [
                { "type": "MX", "name": "send", "value": "feedback-smtp.ap-northeast-1.amazonses.com",
                  "priority": 10 },
                { "type": "TXT", "name": "resend._domainkey", "value": "p=MIGf" },
            ] }),
            ),
        };
        assert_eq!(
            lines(Ok(Listing::from(vec![domain.clone()]))),
            [
                "cloudflare/example.com/dns_record/A/www.example.com new comment: locket <id>, \
                 content: 192.0.2.1, proxied: false, ttl: 1",
                "cloudflare/example.com/dns_record/MX/send.example.com new comment: locket <id> \
                 mail, content: feedback-smtp.ap-northeast-1.amazonses.com, priority: 10, \
                 proxied: false, ttl: 1",
                "cloudflare/example.com/dns_record/TXT/resend._domainkey.example.com new \
                 comment: locket <id> mail, content: p=MIGf, proxied: false, ttl: 1",
            ][..]
        );
        let unread = Listed {
            fields: given(
                json!({ "region": "ap-northeast-1", "status": "pending", "records": [
                { "type": "SRV", "name": "_sip._tcp", "value": "10 5 5060 sip.example.com" },
            ] }),
            ),
            ..domain
        };
        assert_eq!(
            lines(Ok(Listing::from(vec![unread])))[1..],
            [
                "cloudflare/example.com/dns_record/MX/send.example.com failed unsupported record \
                 `SRV _sip._tcp` Resend requires of `example.com`",
                "cloudflare/example.com/dns_record/TXT/resend._domainkey.example.com failed \
                 unsupported record `SRV _sip._tcp` Resend requires of `example.com`",
                "cloudflare/example.com/dns_record/TXT/send.example.com failed unsupported \
                 record `SRV _sip._tcp` Resend requires of `example.com`",
            ][..]
        );

        for (required, keys, named) in [
            (
                vec![(
                    "mail",
                    json!({ "resend": { "example.org": {
                    "region": "us-east-1", "key": "resend-key" } } }),
                )],
                keys.clone(),
                "Resend domain `example.org` of host `mail` is in no zone",
            ),
            (
                vec![(
                    "mail",
                    json!({ "resend": { "example.com": {
                    "region": "us-east-1", "key": "other-key" } } }),
                )],
                keys.clone(),
                "Resend key `other-key` of host `mail` not opened",
            ),
            (
                vec![
                    (
                        "mail",
                        json!({ "resend": { "example.com": {
                        "region": "us-east-1", "key": "resend-key" } } }),
                    ),
                    (
                        "relay",
                        json!({ "resend": { "example.com": {
                        "region": "us-east-1", "key": "resend-key" } } }),
                    ),
                ],
                keys.clone(),
                "duplicate Resend domain `example.com`: hosts `mail` and `relay` send from it",
            ),
        ] {
            let required: BTreeMap<Name, Requirements> = required
                .iter()
                .map(|(host, value)| (name(host), self::required(value.clone())))
                .collect();
            let refusal = declared()
                .with_requirements(&dev(), &stated(), &required, &keys)
                .expect_err("a refusal")
                .to_string();
            assert!(refusal.contains(named), "{refusal}");
        }
    }

    // Two statements of one object are refused: one record stated twice, or one record stated
    // twice in two notations of its content, which name one object as the plan matches it.
    #[test]
    fn one_object_declared_twice_is_refused() {
        let record = json!({ "type": "A", "content": "203.0.113.7" });
        let short = json!({ "type": "AAAA", "content": "2001:db8::1" });
        let long = json!({ "type": "AAAA", "content": "2001:0db8:0000:0000:0000:0000:0000:0001" });
        let zone = || {
            Declared::new([Source {
                provider: "cloudflare",
                account: "012.dev",
                text: "",
            }])
            .expect("the zone")
        };
        for records in [[record.clone(), record], [long, short]] {
            let stated = serde_json::from_value(json!({ "v6.012.dev": records })).expect("records");
            let refused = zone()
                .with_requirements(&dev(), &stated, &BTreeMap::new(), &Keys::default())
                .expect_err("one record twice");
            assert!(matches!(refused, Error::Declared(_)), "{refused:?}");
        }
    }

    /// Returns `required`, each host by name, and the keys of each bucket it states, of a
    /// generated root.
    fn with_keys(required: &[(&str, Json)]) -> (BTreeMap<Name, Requirements>, Keys) {
        let required: BTreeMap<Name, Requirements> = required
            .iter()
            .map(|(host, value)| (name(host), self::required(value.clone())))
            .collect();
        let locket = identity::Seed::<identity::Root>::generate().child(&name("dev"));
        let buckets = required
            .iter()
            .flat_map(|(host, required)| {
                let seed = locket.child(host);
                required.buckets.keys().map(move |bucket| {
                    let key = *seed.p256_key(bucket.as_str()).verifying_key();
                    ((host.clone(), bucket.clone()), key)
                })
            })
            .collect();
        let keys = Keys {
            buckets,
            ..Keys::default()
        };
        (required, keys)
    }

    /// A bucket of `project`, written to daily.
    fn bucket(project: &str) -> Json {
        json!({ "project": project, "every": "1d" })
    }

    // A host's bucket declares the locket's pool in its project, the bucket's provider, which
    // admits the host's key's tokens of its own subject alone, and the bucket, in the region of
    // the project's first cloud host for a host outside it, its role held by the subject's
    // principal; the pool is declared once for every bucket of the project.
    #[test]
    fn a_hosts_bucket_declares_its_provider_and_the_pool() {
        let (required, keys) = with_keys(&[
            (
                "laptop",
                json!({ "buckets": { "backup": bucket(PROJECT) } }),
            ),
            ("relay", json!({ "buckets": { "logs": bucket(PROJECT) } })),
        ]);
        let declaration = declared()
            .with_requirements(&dev(), &stated(), &required, &keys)
            .expect("the declaration");
        let mut rendered = String::new();
        for (resource, fields) in declaration.resources() {
            let Kind::GoogleCloud(
                kind @ (google_cloud::Kind::Pool
                | google_cloud::Kind::Provider { .. }
                | google_cloud::Kind::HostBucket { .. }),
            ) = &resource.kind
            else {
                continue;
            };
            let mut fields = fields.clone();
            if let Some(jwks) = fields.get_mut("jwks") {
                let parsed: Json =
                    serde_json::from_str(jwks.as_str().expect("text")).expect("JSON");
                assert_eq!(parsed["keys"][0]["crv"], "P-256");
                *jwks = json!("<jwks>");
            }
            rendered.push_str(&format!("{kind} {}\n", Json::from_iter(fields)));
        }
        expect![[r#"
            pool {"disabled":false}
            provider/laptop/backup {"condition":"assertion.sub == 'laptop-backup'","disabled":false,"issuer":"https://locket.invalid","jwks":"<jwks>"}
            provider/relay/logs {"condition":"assertion.sub == 'relay-logs'","disabled":false,"issuer":"https://locket.invalid","jwks":"<jwks>"}
            bucket/laptop/backup {"location":"US-CENTRAL1","members":["principal://iam.googleapis.com/projects/123456789012/locations/global/workloadIdentityPools/locket-dev/subject/laptop-backup"],"softDelete":7776000}
            bucket/relay/logs {"location":"US-CENTRAL1","members":["principal://iam.googleapis.com/projects/123456789012/locations/global/workloadIdentityPools/locket-dev/subject/relay-logs"],"softDelete":7776000}
        "#]].assert_eq(&rendered);
    }

    // A bucket is refused, naming it, its host and its project, when its project is undeclared
    // or holds no cloud host to place it, its key is not derived, its name or its provider's id
    // is one Cloud Storage or IAM refuses, or it is another bucket's name.
    #[test]
    fn a_bucket_google_refuses_is_refused() {
        let long = "b".repeat(40);
        let cases: Vec<Vec<(&str, Json)>> = vec![
            vec![(
                "laptop",
                json!({ "buckets": { "backup": bucket("elsewhere") } }),
            )],
            vec![(
                "laptop",
                json!({ "buckets": { long.as_str(): bucket(PROJECT) } }),
            )],
            vec![("a", json!({ "buckets": { "b": bucket(PROJECT) } }))],
            vec![
                (
                    "laptop",
                    json!({ "buckets": { "dev-backup": bucket(PROJECT) } }),
                ),
                (
                    "laptop-dev",
                    json!({ "buckets": { "backup": bucket(PROJECT) } }),
                ),
            ],
        ];
        let mut rendered = String::new();
        for case in &cases {
            let (required, keys) = with_keys(case);
            let refused = declared()
                .with_requirements(&dev(), &stated(), &required, &keys)
                .expect_err("a refusal");
            assert!(matches!(refused, Error::Declared(_)), "{refused:?}");
            rendered.push_str(&format!("{refused}\n"));
        }
        let (required, _) = with_keys(&[(
            "laptop",
            json!({ "buckets": { "backup": bucket(PROJECT) } }),
        )]);
        let unkeyed = declared()
            .with_requirements(&dev(), &stated(), &required, &Keys::default())
            .expect_err("no key");
        rendered.push_str(&format!("{unkeyed}\n"));
        let empty = Declared::new([Source {
            provider: "google-cloud",
            account: PROJECT,
            text: "number = 123456789012",
        }])
        .expect("the project")
        .with_hosts(&dev(), [])
        .expect("no hosts");
        let (required, keys) = with_keys(&[(
            "laptop",
            json!({ "buckets": { "backup": bucket(PROJECT) } }),
        )]);
        let placeless = empty
            .with_requirements(&dev(), &Records::new(), &required, &keys)
            .expect_err("no region");
        rendered.push_str(&format!("{placeless}\n"));
        expect![[r#"
            unknown project `elsewhere` of bucket `backup` of host `laptop`: declare it as `accounts/google-cloud/elsewhere.toml`
            invalid bucket `bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb` of host `laptop` in project `acme-infra`: its provider `laptop-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb` is not of 4 to 32 characters
            invalid bucket `b` of host `a` in project `acme-infra`: its provider `a-b` is not of 4 to 32 characters
            invalid bucket `backup` of host `laptop-dev` in project `acme-infra`: its name `acme-infra-dev-laptop-dev-backup` is another bucket's of the locket
            key of bucket `backup` of host `laptop` not derived
            invalid bucket `backup` of host `laptop` in project `acme-infra`: the project holds no cloud host whose region it takes
        "#]].assert_eq(&rendered);
    }
}
