//! The daemon of a host.
//!
//! It connects the host to the log, and runs what the configuration declares for it: the system
//! and the apps, and answers web requests. The log host also serves the log. `locketd secrets` decrypts the secrets of the
//! running system.
//!
//! The state is that of the log and of the running system: a start does the same as a new
//! configuration.

mod apps;
mod host;
mod state;
mod web;

use std::{collections::BTreeMap, env, error::Error, fs, path::Path, time::Duration};

use bytes::Bytes;
use data_encoding::BASE64;
use futures::FutureExt;
use http::Request;
use locket_core::{Author, Connected, Credential, HostName, Key, Log, PublicKey, Storage};
use locket_log::{Store, storage};
use locket_net::{Net, Public, Stream};
use locket_runtime::Runtime;
use locket_web::Web;
use tokio::runtime::Builder;
use tokio::time::{Instant, sleep, timeout};
use tokio::{net::UnixStream, signal::unix, sync::watch};
use tracing_subscriber::{filter::Targets, fmt::layer, prelude::*};

use crate::{
    apps::{Apps, Served},
    state::publish,
};

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

/// The log, once the log host has opened it.
static STORE: tokio::sync::SetOnce<Store> = tokio::sync::SetOnce::const_new();

/// Runs until the process is terminated or the log is closed.
#[tokio::main]
async fn main() -> Result<()> {
    let targets = Targets::new().with_target("locket", tracing::Level::INFO);
    tracing_subscriber::registry().with(layer().without_time()).with(targets).init();
    let file = Path::new(&env::var("CREDENTIALS_DIRECTORY")?).join("locket");
    let credential = serde_json::from_slice::<Credential>(&fs::read(file)?)?;
    if env::args().nth(1).as_deref() == Some("secrets") {
        return host::decrypt_secrets(&credential.key);
    }
    let mut terminate = unix::signal(unix::SignalKind::terminate())?;
    let net = Net::host(credential.key.clone(), Public).await?;
    fs::write("/run/locket/authorized_keys", authorized_key(&credential.locket))?;
    let log = |peer| async { STORE.wait().await.durable(peer) };
    let web = Web::default();
    let router = net.serve(credential.locket, credential.storage.as_ref().map(|_| log), login);
    let router = router.accept(locket_web::ALPN, web.clone()).spawn();
    let online = net.online().map(|()| fs::write("/run/locket/connected", ""));
    let result = tokio::select! {
        result = work(&credential, &net, web) => result,
        Err(error) = online => Err(error.into()),
        _ = terminate.recv() => Ok(()),
    };
    router.shutdown().await?;
    result
}

/// Follows the log, which the log host opens first.
async fn work(credential: &Credential, net: &Net, web: Web) -> Result<()> {
    let Some(storage) = &credential.storage else {
        let log = net.log(credential.log_host);
        return follow(credential, log.clone(), log, net, web).await;
    };
    let store = open(storage).await;
    let host = Author::Host(credential.name.clone());
    tokio::select! {
        result = follow(credential, store.ordered(host.clone()), store.durable(host), net, web) => result,
        () = publish_connected(&credential.name, &store, net.hosts()) => Ok(()),
        error = store.closed() => Err(error.to_string().into()),
    }
}

/// Opens the log, and tries again while its storage is unavailable.
async fn open(Storage { url, key }: &Storage) -> Store {
    loop {
        tracing::info!("opening the log at {url}");
        let log: Result<_> = async { Ok(Store::open(storage(url, key.as_deref())?).await?) }.await;
        match log {
            Ok(store) => return store,
            Err(error) => tracing::error!("the log can't be opened: {error}"),
        }
        sleep(Duration::from_secs(5)).await;
    }
}

/// Runs what the log declares for this host, and publishes its state.
async fn follow<L: Log + 'static, D: Log + Clone + 'static>(
    credential: &Credential,
    log: L,
    durable: D,
    net: &Net,
    web: Web,
) -> Result<()> {
    let (host, key) = (credential.name.clone(), credential.key.clone());
    let runtime = Runtime::new(host.clone(), key, log, durable.clone(), web::Internet::new()?)?;
    let (served, apps) = watch::channel(Served::new());
    let respond = move |name, request: Request<Bytes>| {
        let app = apps.borrow().get(&name).cloned();
        async move { Some(app?.respond(request).await) }
    };
    let apps = Apps { host, runtime, running: BTreeMap::new(), served };
    let threads = Builder::new_multi_thread().enable_all().on_thread_start(give_way).build()?;
    let threads = Box::leak(Box::new(threads));
    let (endpoint, requests, log) = (net.endpoint().clone(), credential.clone(), durable.clone());
    threads.spawn(async move {
        if let Err(error) = web.serve(&endpoint, &requests, log, respond).await {
            tracing::error!("web requests are not answered: {error}");
        }
    });
    tokio::select! {
        ended = threads.spawn(apps.follow(credential.locket, durable.clone())) => Ok(ended?),
        () = host::publish_failed(&credential.name, &durable) => Ok(()),
    }
}

/// Gives this thread, which runs apps, a lower priority than those of the log.
fn give_way() {
    let _ = rustix::process::setpriority_process(None, 10);
}

/// Publishes the hosts that are connected, of which the log host is one, and then serves the log.
async fn publish_connected(
    host: &HostName,
    store: &Store,
    mut hosts: watch::Receiver<BTreeMap<HostName, usize>>,
) {
    const LIMIT: Duration = Duration::from_secs(60);
    let start = Instant::now();
    let log = store.durable(Author::Host(host.clone()));
    let before = log.read(&[Key::of::<Connected>("")], None).await.events;
    loop {
        // The hosts that were connected before this start have the same time to connect again.
        let expected = before.iter().filter(|_| start.elapsed() < LIMIT);
        let expected = expected.map(|event| event.key.id().to_owned());
        let connected = hosts.borrow_and_update().clone().into_keys().chain([host.clone()]);
        let connected = connected.map(|host| host.to_string()).chain(expected);
        publish(&log, "", connected.map(|id| (id, Connected::Connected)).collect()).await;
        let _ = STORE.set(store.clone());
        let _ = timeout(LIMIT, hosts.changed()).await;
    }
}

// r[host.login]
/// Connects a login to `sshd`.
async fn login(mut stream: Stream) {
    let connected = async {
        let mut sshd = UnixStream::connect("/run/sshd.socket").await?;
        tokio::io::copy_bidirectional(&mut stream, &mut sshd).await
    };
    if let Err(error) = connected.await {
        tracing::warn!("a login has ended: {error}");
    }
}

/// Returns `key` in the format of the file `authorized_keys`.
fn authorized_key(key: &PublicKey) -> String {
    let encoded = [b"\0\0\0\x0bssh-ed25519\0\0\0\x20", &key.as_bytes()[..]].concat();
    format!("ssh-ed25519 {}\n", BASE64.encode(&encoded))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn sshd_accepts_the_key_of_the_locket() {
        // The public key of RFC 8032, section 7.1, test 1.
        let key = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        let expected = "AAAAC3NzaC1lZDI1NTE5AAAAINdamAGCsQq31Uv+08lkBzoO4XLz2qYjJa8CGmj3B1Ea";
        assert_eq!(authorized_key(&key.parse().unwrap()), format!("ssh-ed25519 {expected}\n"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_is_removed_when_it_has_not_returned() {
        let storage = storage("memory:///", None).unwrap();
        let store = Store::open(storage).await.unwrap();
        let host = "server".parse::<HostName>().unwrap();
        let log = store.ordered(Author::Host(host.clone()));
        let before = ["phone", "workstation"].map(|id| (id.to_owned(), Connected::Connected));
        publish(&log, "", before.into()).await;

        let (hosts, connections) = watch::channel(BTreeMap::new());
        let published = async |limit| {
            let _ = timeout(limit, publish_connected(&host, &store, connections.clone())).await;
            let events = log.read(&[Key::of::<Connected>("")], None).await.events;
            events.iter().map(|event| event.key.id().to_owned()).collect::<BTreeSet<_>>()
        };
        let names = |names: &[&str]| names.iter().map(ToString::to_string).collect();
        hosts.send_replace([("workstation".parse().unwrap(), 1)].into());
        assert_eq!(
            published(Duration::from_secs(59)).await,
            names(&["phone", "server", "workstation"])
        );
        assert_eq!(published(Duration::from_secs(61)).await, names(&["server", "workstation"]));
    }
}
