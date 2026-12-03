//! [`Declared`]: the owner's accounts, read from `accounts/<provider>/<account>.toml`, and the
//! resources they declare.

use std::collections::BTreeMap;
use std::path::PathBuf;

use identity::Name;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

use crate::error::{Error, Result};
use crate::forge::{self, Forge};
use crate::plan::{Fields, Held, Plan, Unresolved};
use crate::requirements::Derived;
use crate::resource::{Kind, Provider, Resource};
use crate::{cloudflare, google_cloud, resend};

/// The directory of the owner's accounts, at the declaration's root.
pub const ACCOUNTS: &str = "accounts";

/// One account as the declaration holds it, `accounts/<provider>/<account>.toml`: its
/// provider's directory name, its own name, and the text of its file.
#[derive(Debug, Clone)]
pub struct Source<'a> {
    /// The directory under `accounts/`: the provider's name.
    pub provider: &'a str,
    /// The file's stem: the account's name.
    pub account: &'a str,
    /// The file's text: the account's settings and resources.
    pub text: &'a str,
}

/// An account's file, parsed as its provider's grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum File {
    /// `accounts/cloudflare/<zone>.toml`: a zone and its settings; or
    /// `accounts/cloudflare/<account-id>.toml`: the Cloudflare account and its R2 buckets.
    Cloudflare(cloudflare::Directory),
    /// `accounts/<forge>/<login>.toml`: an owner and its repositories.
    Forge(forge::Owner),
    /// A sending domain a host states, or stated in its previous system.
    Resend(resend::Domain),
    /// A project the locket names, or `accounts/google-cloud/<project>.toml`, whose resources
    /// the locket's hosts declare.
    GoogleCloud(google_cloud::Project),
}

/// Returns `text`, the file `path`, parsed as `T`.
pub(crate) fn parse<T: DeserializeOwned>(path: &str, text: &str) -> Result<T> {
    toml::from_str(text).map_err(|source| Error::Toml {
        path: PathBuf::from(path),
        source,
    })
}

/// Declares `resource` with `fields` among `resources`.
///
/// # Errors
///
/// [`Error::Declared`] when another declared resource names the object it names.
pub(crate) fn insert(
    resources: &mut BTreeMap<Resource, Fields<Json>>,
    resource: Resource,
    fields: Fields<Json>,
) -> Result<()> {
    let named = resources.keys().find(|other| {
        other.account == resource.account
            && (other.kind.names(&resource.kind) || resource.kind.names(&other.kind))
    });
    if let Some(named) = named {
        return Err(Error::declared(format!(
            "duplicate object: `{resource}` and `{named}` name one object"
        )));
    }
    resources.insert(resource, fields);
    Ok(())
}

/// Returns whether `name` is lower-case DNS labels joined by dots.
fn labels(name: &str) -> bool {
    name.split('.').all(|label| label.parse::<Name>().is_ok())
}

impl File {
    /// Returns `source`, the account file `path` of `provider`, parsed.
    fn new(provider: Provider, path: &str, source: &Source<'_>) -> Result<File> {
        Ok(match provider {
            Provider::Cloudflare if cloudflare::Account::names(source.account) => {
                let account = parse::<cloudflare::Account>(path, source.text)?;
                account.validate(path)?;
                File::Cloudflare(cloudflare::Directory::Account(account))
            }
            Provider::Cloudflare => {
                let zone = parse::<cloudflare::Zone>(path, source.text)?;
                zone.validate(path)?;
                File::Cloudflare(cloudflare::Directory::Zone(zone))
            }
            Provider::Forge(_) => File::Forge(parse(path, source.text)?),
            Provider::Resend => {
                return Err(Error::declared(format!(
                    "unsupported file `{path}`: a host states each Resend domain it sends from as \
                     `locket.resend.<domain>`"
                )));
            }
            Provider::GoogleCloud => File::GoogleCloud(parse(path, source.text)?),
        })
    }

    /// Returns the resources the files declare, each with its declared fields.
    fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        match self {
            File::Cloudflare(file) => file.resources(),
            File::Forge(file) => file
                .resources()
                .into_iter()
                .map(|(kind, fields)| (Kind::Forge(kind), fields))
                .collect(),
            File::Resend(file) => file
                .resources()
                .into_iter()
                .map(|(kind, fields)| (Kind::Resend(kind), fields))
                .collect(),
            File::GoogleCloud(_) => Vec::new(),
        }
    }
}

/// The locket whose hosts' records a zone's client reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Owner {
    /// None: a zone's client reads no marked record.
    #[default]
    Absent,
    /// A locket whose hosts did not evaluate: no zone is read.
    Unevaluated,
    /// The locket of this id, whose marked records a zone's client reads.
    Locket(String),
}

/// The owner's accounts, and the resources they declare.
///
/// A `Declared` exists only if every account's file parses as its provider's grammar, every
/// account's name is lower-case DNS labels joined by dots, and no two resources name one object.
/// A Google Cloud project is read only once [`Declared::with_hosts`] gave the locket's hosts,
/// which name it and declare its resources; [`Declared::with_requirements`] adds what the hosts derive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declared {
    pub(crate) accounts: BTreeMap<(Provider, String), File>,
    pub(crate) resources: BTreeMap<Resource, Fields<Json>>,
    pub(crate) derived: Vec<Derived>,
    pub(crate) owner: Owner,
}

impl Declared {
    /// Returns the declaration of a locket whose hosts did not evaluate: no zone is read, as
    /// what its hosts derive of it is unknown.
    #[must_use]
    pub fn unevaluated(self) -> Declared {
        Declared {
            owner: Owner::Unevaluated,
            ..self
        }
    }

    /// Returns the plan of the declaration against `held`, as [`Plan::new`] plans, with each
    /// record the hosts derive from what another account holds resolved as `held` holds it: an
    /// address record from its cloud host's address, a Resend domain's records from the domain;
    /// pending while that is not held, failed while its account is unread, and failed where a
    /// record resolved is one another source declares.
    #[must_use]
    pub fn plan(&self, held: &Held) -> Plan {
        let mut declared = self.resources.clone();
        let mut unresolved = BTreeMap::new();
        for (resource, fields, why) in self
            .derived
            .iter()
            .flat_map(|derived| derived.resolve(held))
        {
            match why {
                Some(why) => {
                    unresolved.insert(resource, (fields, why));
                }
                None => {
                    if let Err(error) = insert(&mut declared, resource.clone(), fields.clone()) {
                        let failure = crate::Failure::Refused(error.to_string());
                        unresolved.insert(resource, (fields, Unresolved::Failed(failure)));
                    }
                }
            }
        }
        Plan::of(&declared, &unresolved, held)
    }

    /// Returns the declaration with `locket` and `hosts`, the locket's cloud hosts, given to
    /// each project, and their resources: in each project the locket's network, and each host's
    /// address, firewall rule and instance. Each project is read as the locket's alone.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when a host names a project `accounts/google-cloud/` does not declare,
    /// or a name of its objects is one Compute or Cloud Storage refuses
    /// ([`google_cloud::Locket::refused`]).
    pub fn with_hosts(
        mut self,
        locket: &google_cloud::Locket,
        hosts: impl IntoIterator<Item = google_cloud::Host>,
    ) -> Result<Declared> {
        let mut projects: BTreeMap<String, Vec<google_cloud::Host>> = BTreeMap::new();
        for host in hosts {
            let (name, project) = (&host.name, &host.project);
            let account = (Provider::GoogleCloud, project.clone());
            if !self.accounts.contains_key(&account) {
                return Err(Error::declared(format!(
                    "unknown project `{project}` of host `{name}`: declare it as \
                     `{ACCOUNTS}/google-cloud/{project}.toml`"
                )));
            }
            projects.entry(project.clone()).or_default().push(host);
        }
        for ((_, project), file) in &mut self.accounts {
            if let File::GoogleCloud(declared) = file {
                let hosts = projects.remove(project).unwrap_or_default();
                for (kind, fields) in google_cloud::resources(locket, project, &hosts)? {
                    let resource = Resource {
                        account: project.clone(),
                        kind: Kind::GoogleCloud(kind),
                    };
                    insert(&mut self.resources, resource, fields)?;
                }
                declared.locket = Some((locket.clone(), hosts));
            }
        }
        Ok(self)
    }

    /// Returns the declaration of `accounts`.
    ///
    /// # Errors
    ///
    /// [`Error::Toml`] when an account's file breaks its provider's grammar, and
    /// [`Error::Declared`] when a provider is unknown, an account's name breaks the grammar of
    /// DNS labels joined by dots, a provider takes no file, an account's file states what its
    /// provider forbids, or two resources name one object.
    pub fn new<'a>(accounts: impl IntoIterator<Item = Source<'a>>) -> Result<Declared> {
        let mut declaration = Declared::default();
        for source in accounts {
            let provider = source.provider.parse::<Provider>().map_err(|_| {
                let forges = <Forge as strum::VariantNames>::VARIANTS
                    .iter()
                    .map(|forge| format!("`{forge}`, "));
                Error::declared(format!(
                    "unknown provider `{}` under `{ACCOUNTS}/`: expected `cloudflare`, {}or \
                     `google-cloud`",
                    source.provider,
                    forges.collect::<String>(),
                ))
            })?;
            let path = format!("{ACCOUNTS}/{provider}/{}.toml", source.account);
            if !labels(source.account) {
                return Err(Error::declared(format!(
                    "invalid account `{}` of {provider}: must be lower-case DNS labels joined by \
                     dots",
                    source.account
                )));
            }
            let file = File::new(provider, &path, &source)?;
            for (kind, fields) in file.resources() {
                let resource = Resource {
                    account: source.account.to_owned(),
                    kind,
                };
                insert(&mut declaration.resources, resource, fields)?;
            }
            declaration
                .accounts
                .insert((provider, source.account.to_owned()), file);
        }
        Ok(declaration)
    }

    /// Returns each declared resource with its declared fields.
    #[must_use]
    pub fn resources(&self) -> &BTreeMap<Resource, BTreeMap<String, Json>> {
        &self.resources
    }

    /// Returns the kinds `account` of `provider` declares: what its client reads beside the
    /// kinds its provider creates on request.
    pub(crate) fn scope(&self, provider: Provider, account: &str) -> Vec<&Kind> {
        self.resources
            .keys()
            .filter(|resource| resource.kind.provider() == provider && resource.account == account)
            .map(|resource| &resource.kind)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    // A declaration refuses an unknown provider, a misspelt key, a provider that takes no file, and
    // an account's name other than DNS labels.
    #[test]
    fn a_declaration_refuses_what_its_grammar_forbids() {
        let project = Source {
            provider: "google-cloud",
            account: "acme-infra",
            text: "number = 123456789012",
        };
        let cases = [
            Source {
                provider: "google",
                ..project.clone()
            },
            Source {
                text: "regions = \"x\"",
                ..project.clone()
            },
            Source {
                account: "Locket_012",
                ..project.clone()
            },
            Source {
                provider: "resend",
                account: "012.dev",
                ..project
            },
        ];
        let mut rendered = String::new();
        for source in cases {
            let refused = Declared::new([source]).expect_err("a refused declaration");
            rendered.push_str(&format!("{refused}\n"));
        }
        expect![[r#"
            unknown provider `google` under `accounts/`: expected `cloudflare`, `github`, or `google-cloud`
            failed to parse `accounts/google-cloud/acme-infra.toml`
            invalid account `Locket_012` of google-cloud: must be lower-case DNS labels joined by dots
            unsupported file `accounts/resend/012.dev.toml`: a host states each Resend domain it sends from as `locket.resend.<domain>`
        "#]].assert_eq(&rendered);
    }
}
