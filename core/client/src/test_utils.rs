//! [`Locket`], a locket in one process for tests: its log and blob store on loopback, admitting
//! by the newest `Declaration`, its store host keeping the blobs the log's entries name.

use std::collections::BTreeMap;

use control::admission::{self, Admission, Handshake};
use control::{Declaration, Grant, Roles, Topology, Unit};
use futures_util::StreamExt as _;
use identity::{Credential, Host, Name, Names, Root, Seed};
use iroh::protocol::Router;
use log::{Batch, Log, Offset};
use net::{Endpoint, Loopback};
use tempfile::TempDir;
use tokio::sync::watch;

/// A locket in one process for tests, on its own loopback network: one host, [`Locket::HOST`],
/// the store host, serving the log and the blob store on its endpoint, by the admission of the
/// newest `Declaration` an operator appends ([`Locket::declare`]). The host keeps what the log's
/// entries name and fetches it from each entry's author, as a store host's daemon does.
///
/// # Examples
///
/// ```
/// use client::Client;
/// use client::control::Grant;
/// use client::test_utils::Locket;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let locket = Locket::new().await;
/// let (unit, credential) = locket.unit("site", Grant::default());
/// locket.declare([unit]).await;
/// let client = Client::builder(credential).loopback(locket.network()).connect().await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Locket {
    network: Loopback,
    key: Seed<identity::Locket>,
    credential: Credential<Host>,
    host: Endpoint,
    admission: watch::Sender<Admission>,
    operator: Endpoint,
    log: Log,
    _router: Router,
    _store: TempDir,
}

impl Locket {
    /// The locket's name.
    pub const NAME: &'static str = "test";

    /// The name of its one host.
    pub const HOST: &'static str = "server";

    /// Returns a locket that has no `Declaration` yet: its log and blob store served, and an
    /// operator admitted by the handshake.
    ///
    /// # Panics
    ///
    /// Panics if the log's store or an endpoint cannot be made.
    pub async fn new() -> Locket {
        let network = Loopback::default();
        let root = Seed::<Root>::generate();
        let names = Names {
            locket: name(Locket::NAME),
            host: name(Locket::HOST),
        };
        let credential = Credential::new(&root, names, &[name(Locket::HOST)], None);
        let locket = root.child(&name(Locket::NAME));
        let (admission, admitted) = watch::channel(Admission::new(credential.locket()));
        let admit = admission::host(admitted.clone(), [log::ALPN, blob::ALPN]);
        let host = Endpoint::builder(&credential)
            .loopback(&network)
            .admit(admit);
        let host = host.bind().await.expect("the host's endpoint");
        let store = tempfile::tempdir().expect("a temporary directory");
        let server = log::server::Server::open(store.path(), host.id(), admitted.clone());
        let server = server.expect("the log");
        let stores = credential.stores().to_vec();
        tokio::spawn({
            let (server, host) = (server.clone(), host.clone());
            async move { server.run(&host, stores).await }
        });
        let blobs = blob::Store::memory(&host);
        tokio::spawn(keep(server.clone(), blobs.clone()));
        let router = host
            .router()
            .accept(log::ALPN, server)
            .accept(blob::ALPN, blobs)
            .accept(admission::ALPN, Handshake::new(admission.clone()));

        let operator = admission::operator(&locket, None)
            .loopback(&network)
            .admit(admission::host(admitted.clone(), [blob::ALPN]));
        let operator = operator.bind().await.expect("the operator's endpoint");
        Locket {
            log: Log::new(operator.clone(), credential.stores().iter().copied()),
            operator,
            network,
            key: locket,
            credential,
            host,
            admission,
            _router: router.spawn(),
            _store: store,
        }
    }

    /// Returns the loopback network the locket's endpoints are on.
    #[must_use]
    pub fn network(&self) -> &Loopback {
        &self.network
    }

    /// Returns the locket's key, which derives its host and signs its operators.
    #[must_use]
    pub fn key(&self) -> &Seed<identity::Locket> {
        &self.key
    }

    /// Returns the host's endpoint, a principal of the locket, serving the log and the blob store.
    #[must_use]
    pub fn host(&self) -> &Endpoint {
        &self.host
    }

    /// Returns the operator's endpoint, admitted by the handshake, which appends the
    /// `Declaration` and any other record an operator appends, and admits the locket's principals,
    /// units on the blob store alone, as an operator serving its closures does.
    #[must_use]
    pub fn operator(&self) -> &Endpoint {
        &self.operator
    }

    /// Returns the log as the operator reads and appends to it.
    #[must_use]
    pub fn log(&self) -> &Log {
        &self.log
    }

    /// Returns the host's unit `name`, granted `grant`, and its credential as the host derives
    /// it.
    ///
    /// # Panics
    ///
    /// Panics if `name` is not a name.
    #[must_use]
    pub fn unit(&self, name: &str, grant: Grant) -> (Unit, Credential<identity::Unit>) {
        let credential = self.credential.unit(&self::name(name));
        let unit = Unit {
            host: self.credential.seed().id(),
            name: self::name(name),
            id: credential.seed().id(),
            grant,
        };
        (unit, credential)
    }

    /// Appends the `Declaration` of the host and `units` as the operator, and returns it once
    /// the log's admission holds it, as the log's host takes it from its fold.
    ///
    /// # Panics
    ///
    /// Panics if the units' grants overlap or the log refuses the append.
    pub async fn declare(&self, units: impl IntoIterator<Item = Unit>) -> Declaration {
        let hosts = BTreeMap::from([(name(Locket::HOST), self.credential.seed().id())]);
        let roles = Roles::new(vec![name(Locket::HOST)]).expect("one store host");
        let topology = Topology::new(hosts, roles, units.into_iter().collect());
        let topology = topology.expect("units of the host with disjoint grants");
        let declaration = Declaration::new(topology, BTreeMap::new()).expect("no builds");
        let mut batch = Batch::new();
        batch.put(&declaration);
        let appended = self.log.writer().commit(&batch).await;
        appended.expect("the log takes the operator's declaration");
        self.admission
            .send_modify(|admission| admission.declare(&declaration));
        declaration
    }
}

/// Keeps in `blobs` what the entries `server` holds name, as they change, and fetches each
/// content from its provider: a store host's part, which its daemon runs over the same records
/// with what the core's records name ([`control::fold::Ref::blobs`]).
async fn keep(server: log::server::Server, blobs: blob::Store) {
    let (named, mut kept) = watch::channel(blob::Kept::default());
    let mut records = server.records(Offset::default());
    tokio::spawn(async move {
        while let Some(Ok((topic, record))) = records.next().await {
            named.send_modify(|kept| kept.insert_record(&topic, &record));
        }
    });
    loop {
        let wanted = kept.borrow_and_update().clone();
        // A store that fails keeps what it kept, and a provider that serves nothing leaves its
        // content to the next change.
        if blobs.keep(&wanted).await.is_ok() {
            for (content, provider) in wanted.contents() {
                blobs.fetch(content, [provider]).await.ok();
            }
        }
        if kept.changed().await.is_err() {
            return;
        }
    }
}

/// Returns the name `text`.
fn name(text: &str) -> Name {
    text.parse().expect("a name")
}
