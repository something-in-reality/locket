//! [`Topology`]: the cluster's hosts and the roles they hold, as a `Declaration` carries them, and
//! what the roles decide: the log's [`Access`], the admitted endpoints and the holders of blobs.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Bootstrap, EndpointId, Host, Id, Name};
use log::{Access, Payload as _};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::record::{Declaration, Deploy, Provision, Status};

/// The hosts of each role, by name, as `cluster.toml`'s `[roles]` declares them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Roles {
    /// The host that holds the log.
    pub log: Name,
    /// The host that runs the provisioner, if any.
    pub provisioner: Option<Name>,
    /// The hosts that hold objects.
    pub object: BTreeSet<Name>,
    /// The builders, in declared order.
    pub builder: Vec<Name>,
}

/// An app's placement: the hosts that run it, and its public domain, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    /// The hosts that run the app.
    pub hosts: BTreeSet<Name>,
    /// The domain the app is public at.
    pub domain: Option<String>,
}

/// The cluster's topology: each host's name and id, the hosts of each role, each app's hosts and
/// domain, and the operator's endpoints. Every host a role or an app names is one of its hosts.
///
/// `Topology::new` and serde parse it; the fields are read through its accessors. What the roles
/// decide is [`Access::from`], [`Topology::admitted`] and [`Topology::holders`].
///
/// # Examples
///
/// ```
/// use std::collections::{BTreeMap, BTreeSet};
///
/// use log::Access;
/// use protocol::{Roles, Topology};
///
/// let server = "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98".parse()?;
/// let operator = "d252a4666ac7d8850a67a5c03e803fc0686e0feafdc3456fbc6633c39f117ee7".parse()?;
/// let roles = Roles {
///     log: "server".parse()?,
///     provisioner: None,
///     object: BTreeSet::from(["server".parse()?]),
///     builder: vec!["server".parse()?],
/// };
/// let hosts = BTreeMap::from([("server".parse()?, server)]);
/// let topology = Topology::new(hosts, roles, BTreeMap::new(), BTreeSet::from([operator]))?;
///
/// let access = Access::from(&topology);
/// assert!(access.writes(operator, "declaration"));
/// assert!(access.writes(server.into(), "deploy"));
/// assert!(topology.admitted().contains(&operator));
/// assert_eq!(topology.holders(), BTreeSet::from([server]));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Parts")]
pub struct Topology {
    hosts: BTreeMap<Name, Id<Host>>,
    roles: Roles,
    apps: BTreeMap<Name, App>,
    operators: BTreeSet<EndpointId>,
}

/// A topology's fields before they parse.
#[derive(Deserialize)]
struct Parts {
    hosts: BTreeMap<Name, Id<Host>>,
    roles: Roles,
    apps: BTreeMap<Name, App>,
    operators: BTreeSet<EndpointId>,
}

impl TryFrom<Parts> for Topology {
    type Error = Error;

    fn try_from(parts: Parts) -> Result<Self> {
        let Parts {
            hosts,
            roles,
            apps,
            operators,
        } = parts;
        Topology::new(hosts, roles, apps, operators)
    }
}

impl Topology {
    /// Returns the topology of `hosts`, `roles`, `apps` and `operators`.
    ///
    /// # Errors
    ///
    /// [`Error::Host`] when a role or an app names a host outside `hosts`.
    pub fn new(
        hosts: BTreeMap<Name, Id<Host>>,
        roles: Roles,
        apps: BTreeMap<Name, App>,
        operators: BTreeSet<EndpointId>,
    ) -> Result<Self> {
        let roles_named = [("the log", &roles.log)]
            .into_iter()
            .chain(
                roles
                    .provisioner
                    .iter()
                    .map(|name| ("the provisioner", name)),
            )
            .chain(roles.object.iter().map(|name| ("object", name)))
            .chain(roles.builder.iter().map(|name| ("builder", name)))
            .map(|(holder, name)| (holder.to_owned(), name));
        let apps_named = apps.iter().flat_map(|(app, placement)| {
            let holder = format!("app `{app}`");
            placement
                .hosts
                .iter()
                .map(move |name| (holder.clone(), name))
        });
        let unknown = roles_named
            .chain(apps_named)
            .find(|(_, name)| !hosts.contains_key(*name))
            .map(|(holder, found)| Error::Host {
                holder,
                found: found.clone(),
            });
        if let Some(error) = unknown {
            return Err(error);
        }
        Ok(Topology {
            hosts,
            roles,
            apps,
            operators,
        })
    }

    /// Returns each host's id, by name.
    #[must_use]
    pub fn hosts(&self) -> &BTreeMap<Name, Id<Host>> {
        &self.hosts
    }

    /// Returns the hosts of each role.
    #[must_use]
    pub fn roles(&self) -> &Roles {
        &self.roles
    }

    /// Returns each app's placement, by name.
    #[must_use]
    pub fn apps(&self) -> &BTreeMap<Name, App> {
        &self.apps
    }

    /// Returns the operator's endpoints.
    #[must_use]
    pub fn operators(&self) -> &BTreeSet<EndpointId> {
        &self.operators
    }

    /// Returns the endpoints every host admits: each host's and the operator's.
    #[must_use]
    pub fn admitted(&self) -> BTreeSet<EndpointId> {
        Ids::from(self).admitted()
    }

    /// Returns the hosts that hold blobs: the object hosts and the builders.
    #[must_use]
    pub fn holders(&self) -> BTreeSet<Id<Host>> {
        Ids::from(self).holders()
    }

    /// Returns the id of the host `name`, which a role or an app of this topology names.
    pub(crate) fn id(&self, name: &Name) -> Id<Host> {
        self.hosts[name]
    }
}

impl From<&Topology> for Access {
    /// Returns the log's access table: `declaration` written by the operator's endpoints,
    /// `deploy` by the builders, `status` by every host, `provision` by the provisioner, and
    /// `app/<name>/` by the hosts that run the app.
    fn from(topology: &Topology) -> Self {
        Ids::from(topology).access()
    }
}

/// The ids each role names, from a topology or from a credential's bootstrap topology: the one
/// place the log's access table, the admitted endpoints and the holders derive from.
pub(crate) struct Ids<'a> {
    /// Every host.
    hosts: BTreeSet<Id<Host>>,
    /// The object hosts.
    object: BTreeSet<Id<Host>>,
    /// The builders.
    builders: BTreeSet<Id<Host>>,
    /// The provisioner's host.
    provisioner: Option<Id<Host>>,
    /// Each app's name and hosts.
    apps: Vec<(&'a Name, BTreeSet<Id<Host>>)>,
    /// The operator's endpoints.
    operators: BTreeSet<EndpointId>,
}

impl<'a> From<&'a Topology> for Ids<'a> {
    fn from(topology: &'a Topology) -> Self {
        let ids = |names: &mut dyn Iterator<Item = &Name>| -> BTreeSet<Id<Host>> {
            names.map(|name| topology.id(name)).collect()
        };
        Ids {
            hosts: topology.hosts.values().copied().collect(),
            object: ids(&mut topology.roles.object.iter()),
            builders: ids(&mut topology.roles.builder.iter()),
            provisioner: topology
                .roles
                .provisioner
                .as_ref()
                .map(|name| topology.id(name)),
            apps: topology
                .apps
                .iter()
                .map(|(name, app)| (name, ids(&mut app.hosts.iter())))
                .collect(),
            operators: topology.operators.clone(),
        }
    }
}

impl From<&Bootstrap> for Ids<'_> {
    /// Returns the ids of the bootstrap topology: the log's host and the object hosts are its
    /// hosts, and it names no builder, provisioner or app.
    fn from(bootstrap: &Bootstrap) -> Self {
        let object: BTreeSet<_> = bootstrap.object.iter().copied().collect();
        Ids {
            hosts: object.iter().copied().chain([bootstrap.log]).collect(),
            object,
            builders: BTreeSet::new(),
            provisioner: None,
            apps: Vec::new(),
            operators: bootstrap.operators.iter().copied().collect(),
        }
    }
}

impl Ids<'_> {
    /// Returns the log's access table.
    pub(crate) fn access(&self) -> Access {
        let endpoints = |ids: &BTreeSet<Id<Host>>| {
            ids.iter()
                .copied()
                .map(EndpointId::from)
                .collect::<Vec<_>>()
        };
        let apps = self
            .apps
            .iter()
            .map(|(name, hosts)| (format!("app/{name}/"), endpoints(hosts)));
        [
            (
                Declaration::TOPIC.to_owned(),
                self.operators.iter().copied().collect(),
            ),
            (Deploy::TOPIC.to_owned(), endpoints(&self.builders)),
            (Status::TOPIC.to_owned(), endpoints(&self.hosts)),
            (
                Provision::TOPIC.to_owned(),
                self.provisioner.into_iter().map(EndpointId::from).collect(),
            ),
        ]
        .into_iter()
        .chain(apps)
        .collect()
    }

    /// Returns the admitted endpoints: every host's and the operator's.
    pub(crate) fn admitted(&self) -> BTreeSet<EndpointId> {
        self.hosts
            .iter()
            .copied()
            .map(EndpointId::from)
            .chain(self.operators.iter().copied())
            .collect()
    }

    /// Returns the holders of blobs: the object hosts and the builders.
    pub(crate) fn holders(&self) -> BTreeSet<Id<Host>> {
        self.object.union(&self.builders).copied().collect()
    }

    /// Returns whether `host` holds objects.
    pub(crate) fn holds_objects(&self, host: Id<Host>) -> bool {
        self.object.contains(&host)
    }

    /// Returns whether `host` is a builder.
    pub(crate) fn builds(&self, host: Id<Host>) -> bool {
        self.builders.contains(&host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fold::Newest;

    const SERVER: &str = "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98";
    const DEV: &str = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb";
    const OPERATOR: &str = "d252a4666ac7d8850a67a5c03e803fc0686e0feafdc3456fbc6633c39f117ee7";

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn roles() -> Roles {
        Roles {
            log: name("server"),
            provisioner: None,
            object: BTreeSet::from([name("server")]),
            builder: vec![name("server")],
        }
    }

    // A role or an app naming a host outside the topology's hosts is refused, as built and as
    // read through serde.
    #[test]
    fn role_naming_an_unknown_host_is_refused() {
        let hosts = BTreeMap::from([(name("server"), SERVER.parse().expect("an id"))]);
        let builder = Roles {
            builder: vec![name("server"), name("dev")],
            ..roles()
        };
        let refusal = Topology::new(hosts.clone(), builder, BTreeMap::new(), BTreeSet::new())
            .expect_err("an unknown builder");
        assert!(
            matches!(&refusal, Error::Host { holder, found } if holder == "builder" && found.as_str() == "dev"),
            "{refusal}"
        );
        let app = App {
            hosts: BTreeSet::from([name("dev")]),
            domain: None,
        };
        let apps = BTreeMap::from([(name("status"), app)]);
        let refusal =
            Topology::new(hosts, roles(), apps, BTreeSet::new()).expect_err("an unknown app host");
        assert_eq!(
            refusal.to_string(),
            "expected app `status` to name a host of the topology, found `dev`"
        );

        let text = format!(
            "hosts = {{ server = \"{SERVER}\" }}\n\
             operators = []\n\
             apps = {{}}\n\
             roles = {{ log = \"dev\", object = [], builder = [] }}\n"
        );
        let refusal = toml::from_str::<Topology>(&text).expect_err("an unknown log host");
        assert!(
            refusal.to_string().contains("expected the log"),
            "{refusal}"
        );
    }

    // Before the log holds a declaration, the bootstrap topology answers: the operator writes
    // `declaration`, the log's host and the object hosts write `status`, nobody writes `deploy`,
    // and the object hosts hold blobs.
    #[test]
    fn bootstrap_answers_before_a_declaration() {
        let (server, dev): (Id<Host>, Id<Host>) =
            (SERVER.parse().expect("an id"), DEV.parse().expect("an id"));
        let operator: EndpointId = OPERATOR.parse().expect("an endpoint id");
        let bootstrap = Bootstrap {
            log: server,
            object: vec![dev],
            operators: vec![operator],
        };
        let declarations = Newest::<Declaration>::default();
        let access = declarations.access(&bootstrap);
        assert!(access.writes(operator, Declaration::TOPIC));
        assert!(access.writes(server.into(), Status::TOPIC));
        assert!(access.writes(dev.into(), Status::TOPIC));
        assert!(!access.writes(server.into(), Deploy::TOPIC));
        assert!(!access.writes(operator, Status::TOPIC));
        assert_eq!(
            declarations.admitted(&bootstrap),
            BTreeSet::from([server.into(), dev.into(), operator])
        );
        assert_eq!(declarations.holders(&bootstrap), BTreeSet::from([dev]));
    }
}
