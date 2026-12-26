//! The streams that a host accepts, and the log's functions between hosts.

#![expect(clippy::unwrap_used, reason = "a failed step fails the test")]
#![expect(
    clippy::unused_async_trait_impl,
    reason = "the log of the tests is in memory"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::{Endpoint, presets};
use iroh::protocol::Router;
use iroh::{EndpointAddr, RelayMap};
use locket_core::{
    Accepted, Deployment, Digest, Entry, Event, HostName, Key, LocketKey, Member, Members,
    Position, Prefix, RootKey, SecretKey, Signed, Timestamp, accept,
};
use locket_net::{Client, Contents, Error, Log, Net, serve_socket};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::net::UnixListener;
use tokio::sync::watch;

/// A log that contains one blob and accepts every event.
#[derive(Debug, Default)]
struct OneBlob(Mutex<Vec<u8>>);

impl Log for OneBlob {
    async fn append(&self, events: Vec<Signed<Event>>) -> Result<Position, Error> {
        Ok(events.len() as Position)
    }

    async fn read(&self, _: &Prefix, _: Option<Position>) -> Result<Vec<Entry>, Error> {
        Err(Error::Conflict)
    }

    async fn put_blob(
        &self,
        mut contents: impl AsyncRead + Send + Unpin + 'static,
    ) -> Result<Digest, Error> {
        let mut blob = Vec::new();
        contents.read_to_end(&mut blob).await?;
        let digest = Digest::of(&blob);
        *self.0.lock().unwrap() = blob;
        Ok(digest)
    }

    async fn get_blob(&self, digest: Digest, offset: u64) -> Result<Contents, Error> {
        let blob = self.0.lock().unwrap().clone();
        if Digest::of(&blob) != digest {
            return Err(Error::Rejected("no such blob".to_owned()));
        }
        let start = usize::try_from(offset).unwrap();
        Ok(Box::pin(io::Cursor::new(blob[start..].to_vec())))
    }
}

fn locket() -> LocketKey {
    let root: RootKey = ("abandon ".repeat(23) + "art").parse().unwrap();
    root.locket(&"home".parse().unwrap())
}

fn host(name: &str) -> SecretKey {
    locket().host(&name.parse().unwrap()).secret_key()
}

/// Binds an endpoint on the loopback interface, without a relay.
async fn bind(key: SecretKey, lookup: &MemoryLookup) -> Net {
    let builder = Endpoint::builder(presets::Minimal).secret_key(key);
    let builder = builder.clear_ip_transports().address_lookup(lookup.clone());
    let builder = builder.bind_addr((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let endpoint = builder.bind().await.unwrap();
    let address = EndpointAddr::new(endpoint.id()).with_ip_addr(endpoint.bound_sockets()[0]);
    lookup.set_endpoint_info(address);
    Net::new(endpoint, RelayMap::empty())
}

/// Returns a deployment whose members are `hosts`.
fn deployment(hosts: &[&str]) -> Signed<Event> {
    let key = locket().secret_key();
    let member = |name: &&str| {
        let key = locket().host(&name.parse().unwrap());
        let member = Member {
            endpoint_id: key.secret_key().public(),
            recipient: key.identity().to_public(),
            deploy: false,
        };
        (name.parse::<HostName>().unwrap(), member)
    };
    let members = Members {
        version: 1,
        hosts: hosts.iter().map(member).collect(),
    };
    let deployment = Deployment {
        members: Signed::sign(&members, &key).unwrap(),
        log: "server".parse().unwrap(),
        builder: "server".parse().unwrap(),
        systems: BTreeMap::new(),
        deletions: BTreeSet::new(),
    };
    let event = Event {
        key: Key::Deployment,
        version: 1,
        value: Some(serde_json::to_value(&deployment).unwrap()),
        blob: Some(Digest::of(b"")),
        time: Timestamp::UNIX_EPOCH,
    };
    Signed::sign(&event, &key).unwrap()
}

/// The host `server`, its newest deployment, and two hosts that call it.
struct Network {
    newest: watch::Sender<Option<Arc<Accepted>>>,
    server: Net,
    _router: Router,
    workstation: Net,
    laptop: Net,
}

async fn network() -> Network {
    let lookup = MemoryLookup::new();
    let server = bind(host("server"), &lookup).await;
    let newest = watch::Sender::new(None);
    Network {
        _router: server.serve(newest.subscribe(), OneBlob::default()),
        newest,
        server,
        workstation: bind(host("workstation"), &lookup).await,
        laptop: bind(host("laptop"), &lookup).await,
    }
}

impl Network {
    fn deploy(&self, hosts: &[&str]) {
        let accepted = accept(deployment(hosts), &locket().secret_key().public(), None);
        self.newest.send_replace(Some(Arc::new(accepted.unwrap())));
    }
}

//@ reference: stream.member
#[tokio::test]
async fn a_host_accepts_streams_from_members() {
    let network = network().await;
    let server = host("server").public();
    let [member, stranger] = [&network.workstation, &network.laptop].map(|net| net.host(server));
    let everything: Prefix = "".parse().unwrap();

    // Without a deployment, a host accepts a deployment and nothing else.
    let read = stranger.read(&everything, None).await;
    assert!(matches!(read, Err(Error::Rejected(_))), "{read:?}");
    let put = stranger.put_blob(io::Cursor::new(vec![0; 1 << 20])).await;
    assert!(matches!(put, Err(Error::Rejected(_))), "{put:?}");
    let events = vec![deployment(&["server", "workstation"])];
    assert_eq!(stranger.append(events.clone()).await, Ok(1));

    network.deploy(&["server", "workstation"]);
    let appended = stranger.append(events.clone()).await;
    assert!(matches!(appended, Err(Error::Rejected(_))), "{appended:?}");
    assert_eq!(member.append(events).await, Ok(1));
    assert_eq!(member.read(&everything, None).await, Err(Error::Conflict));

    // The newest deployment decides, also on an open connection.
    network.deploy(&["server", "laptop"]);
    let read = member.read(&everything, None).await;
    assert!(matches!(read, Err(Error::Rejected(_))), "{read:?}");
    assert_eq!(stranger.read(&everything, None).await, Err(Error::Conflict));
}

//@ reference: system.confirm
#[tokio::test]
async fn a_host_is_connected_once_it_reaches_another_one() {
    let network = network().await;
    let wait = Duration::from_millis(200);
    let connected = tokio::time::timeout(wait, network.laptop.connected()).await;
    assert!(connected.is_err(), "no relay and no host was reached");

    let itself = network.laptop.host(host("laptop").public());
    let absent = network.laptop.host(host("absent").public());
    for client in [itself, absent] {
        let read = client.read(&"".parse().unwrap(), None).await;
        assert!(matches!(read, Err(Error::Unavailable(_))), "{read:?}");
    }
    let connected = tokio::time::timeout(wait, network.laptop.connected()).await;
    assert!(connected.is_err(), "the host has reached only itself");

    let server = network.laptop.host(host("server").public());
    server.append(Vec::new()).await.unwrap();
    network.laptop.connected().await;
    drop(network.server);
}

/// Fails after it has returned some bytes.
fn interrupted() -> impl AsyncRead + Send + Unpin + 'static {
    tokio_util::io::StreamReader::new(futures::stream::iter([
        Ok(io::Cursor::new(vec![1; 100_000])),
        Err(io::Error::other("the disk failed")),
    ]))
}

async fn transfer(log: &Client) {
    let blob: Vec<u8> = (0..3_000_000_u32).flat_map(u32::to_le_bytes).collect();
    let digest = log.put_blob(io::Cursor::new(blob.clone())).await.unwrap();
    assert_eq!(digest, Digest::of(&blob));

    let mut read = Vec::new();
    let mut contents = log.get_blob(digest, 1_000_000).await.unwrap();
    contents.read_to_end(&mut read).await.unwrap();
    assert!(read == blob[1_000_000..]);

    let absent = log.get_blob(Digest::of(b"absent"), 0).await.err();
    assert_eq!(absent, Some(Error::Rejected("no such blob".to_owned())));

    // A part of a blob is not stored as a blob.
    let put = log.put_blob(interrupted()).await;
    assert!(matches!(put, Err(Error::Unavailable(_))), "{put:?}");
    assert!(log.get_blob(digest, 0).await.is_ok());
}

#[tokio::test]
async fn a_blob_is_transferred_whole() {
    let network = network().await;
    network.deploy(&["server", "laptop"]);
    transfer(&network.laptop.host(host("server").public())).await;

    let directory = tempfile::tempdir().unwrap();
    let path: &Path = &directory.path().join("locketd.sock");
    let listener = UnixListener::bind(path).unwrap();
    tokio::spawn(serve_socket(listener, OneBlob::default()));
    transfer(&Client::socket(path.to_owned())).await;
}
