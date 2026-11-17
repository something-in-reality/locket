//! [`Sets`]: what the newest `Declaration` decides of this host's endpoint, derived in one place:
//! the endpoints it admits, the operator's endpoints exec answers, the other hosts the homes sync
//! with, the log's access table, and the declaration itself for the parts that read it before its
//! fold opens. Before the log holds a `Declaration`, the credential's bootstrap topology decides
//! each.

use std::collections::BTreeSet;
use std::convert::Infallible;

use anyhow::{Context as _, Result};
use identity::{Bootstrap, EndpointId};
use log::Access;
use log::server::Server;
use protocol::{Declaration, Newest};
use tokio::sync::watch;

/// The dynamic sets of the newest `Declaration`, each a watch channel a part reads.
#[derive(Debug)]
pub(crate) struct Sets {
    host: EndpointId,
    admitted: watch::Sender<BTreeSet<EndpointId>>,
    operators: watch::Sender<BTreeSet<EndpointId>>,
    peers: watch::Sender<BTreeSet<EndpointId>>,
    access: watch::Sender<Access>,
    declarations: watch::Sender<Newest<Declaration>>,
}

impl Sets {
    /// Returns the sets `declarations` decides for `host`, or `bootstrap` before it holds a
    /// `Declaration`.
    pub(crate) fn new(
        host: EndpointId,
        declarations: &Newest<Declaration>,
        bootstrap: &Bootstrap,
    ) -> Sets {
        Sets {
            host,
            admitted: watch::Sender::new(declarations.admitted(bootstrap)),
            operators: watch::Sender::new(operators(declarations, bootstrap)),
            peers: watch::Sender::new(peers(host, declarations, bootstrap)),
            access: watch::Sender::new(declarations.access(bootstrap)),
            declarations: watch::Sender::new(declarations.clone()),
        }
    }

    /// Returns the endpoints the host admits.
    pub(crate) fn admitted(&self) -> watch::Receiver<BTreeSet<EndpointId>> {
        self.admitted.subscribe()
    }

    /// Returns the operator's endpoints.
    pub(crate) fn operators(&self) -> watch::Receiver<BTreeSet<EndpointId>> {
        self.operators.subscribe()
    }

    /// Returns the other hosts of the cluster.
    pub(crate) fn peers(&self) -> watch::Receiver<BTreeSet<EndpointId>> {
        self.peers.subscribe()
    }

    /// Returns the log's access table.
    pub(crate) fn access(&self) -> watch::Receiver<Access> {
        self.access.subscribe()
    }

    /// Returns the newest `Declaration`, as the fold [`Sets::follow`] follows holds it.
    pub(crate) fn declarations(&self) -> watch::Receiver<Newest<Declaration>> {
        self.declarations.subscribe()
    }

    /// Replaces each set that `declarations` decides otherwise, notifying its readers.
    fn update(&self, declarations: &Newest<Declaration>, bootstrap: &Bootstrap) {
        replace(&self.admitted, declarations.admitted(bootstrap));
        replace(&self.operators, operators(declarations, bootstrap));
        replace(&self.peers, peers(self.host, declarations, bootstrap));
        replace(&self.access, declarations.access(bootstrap));
        self.declarations.send_replace(declarations.clone());
    }

    /// Follows the fold `declarations`, updating the sets on each change.
    ///
    /// # Errors
    ///
    /// The fold ending.
    pub(crate) async fn follow(
        self,
        mut declarations: watch::Receiver<Newest<Declaration>>,
        bootstrap: Bootstrap,
    ) -> Result<Infallible> {
        loop {
            self.update(&declarations.borrow_and_update(), &bootstrap);
            declarations
                .changed()
                .await
                .context("the declaration fold ended")?;
        }
    }
}

/// Returns the operator's endpoints of the newest declaration's topology, or `bootstrap`'s.
fn operators(declarations: &Newest<Declaration>, bootstrap: &Bootstrap) -> BTreeSet<EndpointId> {
    declarations.get().map_or_else(
        || bootstrap.operators.iter().copied().collect(),
        |declaration| declaration.payload.topology.operators().clone(),
    )
}

/// Returns the hosts of the newest declaration's topology, or `bootstrap`'s log and object
/// hosts, without `host`.
fn peers(
    host: EndpointId,
    declarations: &Newest<Declaration>,
    bootstrap: &Bootstrap,
) -> BTreeSet<EndpointId> {
    let hosts: BTreeSet<EndpointId> = match declarations.get() {
        Some(declaration) => declaration
            .payload
            .topology
            .hosts()
            .values()
            .copied()
            .map(EndpointId::from)
            .collect(),
        None => bootstrap
            .object
            .iter()
            .chain([&bootstrap.log])
            .copied()
            .map(EndpointId::from)
            .collect(),
    };
    hosts.into_iter().filter(|peer| *peer != host).collect()
}

/// Sends `value` on `sender` when it differs from the value held.
fn replace<T: PartialEq>(sender: &watch::Sender<T>, value: T) {
    sender.send_if_modified(|held| {
        let modified = *held != value;
        if modified {
            *held = value;
        }
        modified
    });
}

/// Serves the log's access table from `access` until the log's store stops writing.
///
/// # Errors
///
/// The store stopping after a failed commit, and the sets ending.
pub(crate) async fn serve_log(
    server: Server,
    mut access: watch::Receiver<Access>,
) -> Result<Infallible> {
    loop {
        server.set_access(access.borrow_and_update().clone());
        tokio::select! {
            () = server.closed() => {
                anyhow::bail!("the log's store stopped writing after a failed commit")
            }
            changed = access.changed() => changed.context("the access table ended")?,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use identity::{Host, Id, SecretKey};
    use log::{Offset, Payload as _, Record};
    use nix::FlakeRef;
    use object::Closure;
    use protocol::{Deploy, Roles, Status, Topology};

    use super::*;

    /// Returns the id of the key of `seed`.
    fn id(seed: u8) -> Id<Host> {
        SecretKey::from_bytes(&[seed; 32])
            .public()
            .to_string()
            .parse()
            .expect("an id")
    }

    /// Returns a `Declaration` record whose topology names `hosts`, a log and builder on the
    /// first, and `operator`.
    fn declaration(hosts: &[(&str, Id<Host>)], operator: EndpointId) -> Record<Declaration> {
        let name = |text: &str| text.parse().expect("a name");
        let roles = Roles {
            log: name(hosts[0].0),
            provisioner: None,
            object: BTreeSet::new(),
            builder: vec![name(hosts[0].0)],
        };
        let hosts = hosts.iter().map(|(text, id)| (name(text), *id)).collect();
        let topology = Topology::new(hosts, roles, BTreeMap::new(), BTreeSet::from([operator]))
            .expect("a topology");
        Record {
            offset: Offset::from(3),
            time: "2026-11-01T09:00:00Z".parse().expect("a time"),
            author: operator,
            payload: Declaration {
                source: "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-source"
                    .parse()
                    .expect("a store path"),
                closure: Closure::from(iroh_blobs::Hash::new(b"declaration")),
                belmont: FlakeRef::from("github:012-dev/belmont".to_owned()),
                topology,
            },
        }
    }

    // Before a declaration the bootstrap decides each set; once the fold holds one, every set
    // follows it, and a later declaration replaces them again.
    #[tokio::test]
    async fn sets_follow_the_declaration_fold() {
        let (log, object, builder) = (id(1), id(2), id(3));
        let (operator, later) = (EndpointId::from(id(9)), EndpointId::from(id(10)));
        let bootstrap = Bootstrap {
            log,
            object: vec![object],
            operators: vec![operator],
        };
        let (fold, declarations) = watch::channel(Newest::default());
        let sets = Sets::new(log.into(), &declarations.borrow(), &bootstrap);
        let (mut admitted, mut operators, mut access, mut peers) = (
            sets.admitted(),
            sets.operators(),
            sets.access(),
            sets.peers(),
        );
        assert_eq!(*peers.borrow_and_update(), BTreeSet::from([object.into()]));
        assert_eq!(
            *admitted.borrow(),
            BTreeSet::from([log.into(), object.into(), operator])
        );
        assert_eq!(*operators.borrow(), BTreeSet::from([operator]));
        assert!(!access.borrow().writes(builder.into(), Deploy::TOPIC));
        tokio::spawn(sets.follow(declarations, bootstrap));

        fold.send_modify(|newest| {
            newest.extend([declaration(&[("dev", builder), ("log", log)], later)]);
        });
        admitted.changed().await.expect("the admitted set changes");
        assert_eq!(
            *admitted.borrow_and_update(),
            BTreeSet::from([log.into(), builder.into(), later])
        );
        operators.changed().await.expect("the operators change");
        assert_eq!(*operators.borrow_and_update(), BTreeSet::from([later]));
        peers.changed().await.expect("the peers change");
        assert_eq!(*peers.borrow_and_update(), BTreeSet::from([builder.into()]));
        access.changed().await.expect("the access table changes");
        assert!(access.borrow().writes(builder.into(), Deploy::TOPIC));
        assert!(access.borrow().writes(log.into(), Status::TOPIC));
        assert!(
            !access
                .borrow_and_update()
                .writes(operator, Declaration::TOPIC)
        );

        let mut newer = declaration(&[("log", log)], later);
        newer.offset = Offset::from(8);
        fold.send_modify(|newest| newest.extend([newer]));
        admitted
            .changed()
            .await
            .expect("the admitted set changes again");
        assert_eq!(*admitted.borrow(), BTreeSet::from([log.into(), later]));
        assert!(
            !operators.has_changed().expect("the sets live"),
            "an equal set is left in place"
        );
    }
}
