//! The daemon of a host.
//!
//! It connects the host to the log, runs what the current configuration declares for it, which is
//! the system and the apps, and answers web requests. The log host also serves the log.
//!
//! The state is that of the log and of the running system: a start does the same as a new
//! configuration.

mod apps;
mod backup;
mod launchd;
mod machine;
#[cfg(test)]
pub(crate) mod simulation;
mod system;
pub(crate) mod web;

use std::{collections::BTreeMap, env, io, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use http::Request;
use locket_core::{Author, Connected, Credential, HostName, Log, Record, Storage, publish};
use locket_log::{Store, storage};
use locket_net::{Net, Protocol, Public, Stream};
use locket_runtime::Runtime;
use locket_web::Web;
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use ssh_key::public::{Ed25519PublicKey, KeyData};
use tokio::runtime::{Builder, Handle};
use tokio::time::{Instant, sleep, timeout};
use tokio::{
    signal::unix,
    sync::{SetOnce, watch},
};

use self::apps::{Apps, Served};
use self::machine::{Machine, Native, connect};
pub(crate) use self::system::PARTS;

/// The log, once the log host has opened it.
static STORE: SetOnce<Store> = SetOnce::const_new();

/// The web requests to this host, once it has read the log, and the threads that run the apps.
static WEB: SetOnce<(Handle, Arc<Web>)> = SetOnce::const_new();

/// Writes the secrets of the system to which `link` leads into the directory `/run/secrets`.
pub(crate) async fn secrets(link: &str) -> Result<()> {
    system::decrypt_secrets(&Native, &credential().await?.key, link).await
}

/// Waits until the daemon has been connected, or fails if the host has to reboot.
pub(crate) async fn watch(limit: Duration) -> Result<()> {
    system::watch(&Native, limit).await
}

async fn credential() -> Result<Credential> {
    let directory = env::var("CREDENTIALS_DIRECTORY").context("there is no credential")?;
    let file = Native.read(&Path::new(&directory).join("locket")).await?;
    Ok(serde_json::from_slice(&file.context("there is no credential")?)?)
}

/// Runs the daemon until it is terminated or the log is closed.
pub(crate) async fn run() -> Result<()> {
    let mut terminate = unix::signal(unix::SignalKind::terminate())?;
    permit_files()?;
    let credential = credential().await?;
    let port = env::var("LOCKET_PORT").ok().map(|port| port.parse()).transpose()?;
    let net = Net::host(credential.key.clone(), credential.locket, Public { port }).await?;
    let login_key = KeyData::from(Ed25519PublicKey(*credential.locket.as_bytes()));
    let login_key = ssh_key::PublicKey::from(login_key).to_openssh()?;
    // `sshd` accepts no file below a directory that a group can write, as `/run` of macOS is.
    let directory = if cfg!(target_os = "macos") { "/etc/ssh/locket" } else { "/run/locket" };
    let file = Path::new(directory).join("authorized_keys");
    Native.write(&file, login_key.as_bytes(), None).await?;
    let log = |peer| async { STORE.wait().await.log(peer) };
    let member = net.clone();
    let accept = move |peer, protocol, stream| accept(member.clone(), peer, protocol, stream);
    let router = net.serve(credential.storage.as_ref().map(|_| log), accept);
    let result = tokio::select! {
        result = work(&credential, &net) => result,
        Err(error) = mark_connected(&credential, &net) => Err(error),
        never = backup::listen(&credential, &net) => match never {},
        _ = terminate.recv() => Ok(()),
    };
    router.shutdown().await?;
    result
}

/// Permits 8,192 open files: 1,024 visitors have up to two each, and systemd and launchd permit 1,024
/// and 256 unless a program asks for more.
fn permit_files() -> io::Result<()> {
    let Rlimit { maximum, .. } = getrlimit(Resource::Nofile);
    let current = Some(maximum.map_or(8192, |maximum| maximum.min(8192)));
    Ok(setrlimit(Resource::Nofile, Rlimit { current, maximum })?)
}

// r[host.connected]
/// Creates the file `/run/locket/connected` each time that a relay or another machine has answered
/// this host, and again after 10 s. The log host does so once it has opened the log.
async fn mark_connected(credential: &Credential, net: &Net) -> Result<()> {
    if credential.storage.is_some() {
        STORE.wait().await;
    }
    loop {
        net.online().await;
        Native.write(Path::new(system::CONNECTED), b"", None).await?;
        sleep(Duration::from_secs(10)).await;
    }
}

/// Follows the log, which the log host opens first.
async fn work(credential: &Credential, net: &Net) -> Result<()> {
    let Some(storage) = &credential.storage else {
        let log = net.log(credential.log_host);
        return follow(credential, log, net).await;
    };
    let store = open(storage).await;
    let host = Author::Host(credential.name.clone());
    tokio::select! {
        result = follow(credential, store.log(host), net) => result,
        () = publish_connected(&credential.name, &store, net.hosts()) => Ok(()),
        error = store.closed() => Err(anyhow!("the log is closed: {error}")),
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
async fn follow<L: Log + Clone + 'static>(
    credential: &Credential,
    log: L,
    net: &Net,
) -> Result<()> {
    let (host, key) = (credential.name.clone(), credential.key.clone());
    let runtime = Runtime::new(host.clone(), key.clone(), log.clone(), web::Internet::new()?);
    let (served, apps) = watch::channel(Served::new());
    let respond = move |name, request: Request<Bytes>| {
        let app = apps.borrow().get(&name).cloned();
        async move { Some(app?.respond(request).await) }
    };
    let apps = Apps { host, key, runtime, running: Vec::new(), served };
    let threads = Builder::new_multi_thread().enable_all().on_thread_start(give_way).build()?;
    let threads = &*Box::leak(Box::new(threads));
    let (on_web, requests, durable) = (net.clone(), credential.clone(), log.clone());
    threads.spawn(async move {
        let web = Arc::new(Web::new(&on_web, requests, respond).await);
        let _ = WEB.set((Handle::current(), Arc::clone(&web)));
        web.serve(&durable).await;
    });
    let (follower, durable) = (net.clone(), log.clone());
    tokio::select! {
        ended = threads.spawn_blocking(|| threads.block_on(apps.follow(follower, durable))) => Ok(ended?),
        () = system::publish_failed(&Native, &credential.name, &log) => Ok(()),
        () = backup::publish_saved(&Native, &credential.name, &log) => Ok(()),
        () = net.follow(&log) => Ok(()),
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
    let log = store.log(Author::Host(host.clone()));
    let before = log.read(&[Connected::key("")], None).await.events;
    loop {
        // The hosts that were connected before this start have the same time to connect again.
        let expected = before.iter().filter(|_| start.elapsed() < LIMIT);
        let expected = expected.map(|event| event.key.id());
        let connected = hosts.borrow_and_update().clone().into_keys().chain([host.clone()]);
        let connected = connected.map(|host| host.to_string()).chain(expected);
        publish(&log, "", connected.map(|id| (id, Connected::Connected)).collect()).await;
        let _ = STORE.set(store.clone());
        let _ = timeout(LIMIT, hosts.changed()).await;
    }
}

// r[host.login] r[backup.own]
/// Connects a login to `sshd`, whose address is in `LOCKET_SSHD`, a web request to its app, and a
/// backup or a mirror to the storage.
async fn accept(net: Net, peer: Author, protocol: Protocol, mut stream: Stream) {
    let connected = async {
        match (protocol, &peer) {
            (Protocol::Login, _) => {
                let address = env::var("LOCKET_SSHD").map_err(io::Error::other)?;
                let mut sshd = connect(&address).await?;
                tokio::io::copy_bidirectional(&mut stream, &mut sshd).await.map(drop)
            }
            (Protocol::Web | Protocol::Tls, _) => {
                let (threads, web) = WEB.wait().await;
                threads.spawn(async move { web.serve_host(protocol, stream).await });
                Ok(())
            }
            (Protocol::Backup | Protocol::Mirror, Author::Host(host)) => {
                backup::serve(&net, host, protocol, &mut stream).await.map(drop)
            }
            _ => Err(io::ErrorKind::PermissionDenied.into()),
        }
    };
    // A client ends a login by ending its connection.
    if let Err(error) = connected.await
        && error.kind() != io::ErrorKind::NotConnected
    {
        tracing::warn!("a stream of {peer:?} has ended: {error}");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_host_is_removed_when_it_has_not_returned() {
        let storage = storage("memory:///", None).unwrap();
        let store = Store::open(storage).await.unwrap();
        let host = "server".parse::<HostName>().unwrap();
        let log = store.log(Author::Host(host.clone()));
        let before = ["phone", "workstation"].map(|id| (id.to_owned(), Connected::Connected));
        publish(&log, "", before.into()).await;

        let (hosts, connections) = watch::channel(BTreeMap::new());
        let published = async |limit| {
            let _ = timeout(limit, publish_connected(&host, &store, connections.clone())).await;
            let events = log.read(&[Connected::key("")], None).await.events;
            events.iter().map(|event| event.key.id()).collect::<BTreeSet<_>>()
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
