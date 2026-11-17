//! `belmont lock`: check, resolve, seal, publish.
//!
//! It locks the declaration and writes its resolutions, adds the infra directory to the local
//! store and evaluates every host's system, then publishes: it serves the directory's closure from
//! memory, appends a `Declaration` naming it, and waits until an object host holds it.

use std::env;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::future::{join_all, select_ok};
use identity::Name;
use iroh::protocol::Router;
use lock::{Home, Manifest, Pin, UserName};
use log::Writer;
use nix::{Daemon, FlakeRef, Tree};
use object::Closure;
use object::server::Store;
use protocol::Declaration;

use crate::operator::{Operator, answer};
use crate::pin;
use crate::settings::Settings;

/// How long an object host has to take the declaration's closure.
const HOLD: Duration = Duration::from_secs(300);

/// Locks, checks and publishes the declaration `settings` names.
pub(crate) async fn run(settings: &Settings) -> Result<()> {
    let (_, dir) = settings.cluster()?;
    let root = settings.root()?;
    let manifest = Manifest::open(&dir).with_context(|| format!("reading {}", dir.display()))?;
    let belmont = pin::belmont(manifest.belmont())?;
    let declaration = manifest
        .lock(&root, belmont, home(&settings.infra)?, Pin::resolve)
        .await
        .with_context(|| format!("locking {}", dir.display()))?;
    println!("locked {}", dir.display());

    let mut daemon = Daemon::connect()
        .await
        .context("connecting to the local nix daemon")?;
    let directory = lock::directory(&settings.infra)
        .with_context(|| format!("reading {}", settings.infra.display()))?;
    let tree = Tree::add(&mut daemon, &directory)
        .await
        .context("adding the infra directory to the nix store")?;
    let cluster = build::Cluster::new(tree.clone(), declaration.name())?;
    for host in cluster.declaration().hosts() {
        let system = cluster.system(host).await.with_context(|| {
            format!(
                "evaluating host `{}`; the lock files are written, and nothing was published",
                host.name()
            )
        })?;
        println!("evaluated {} {}", host.name(), system.out_path());
    }

    let operator = Operator::new(declaration, &root).await?;
    let unpublished = "the lock files are written, and nothing was published; run `belmont lock` \
                       again once the cluster answers";
    let (mut writer, log) = writer(&operator).await.context(unpublished)?;
    let store = Store::memory();
    let router = Router::builder(operator.endpoint.clone())
        .accept(object::ALPN, store.clone())
        .spawn();
    let held = store
        .add(tree.store_path(), &mut daemon)
        .await
        .context("adding the directory's closure to the object store")?;
    let closure = Closure::from(held.hash());
    let holders = reachable(&operator).await.context(unpublished)?;
    let record = Declaration {
        source: tree.store_path().clone(),
        closure,
        belmont: FlakeRef::from(operator.declaration.belmont()),
        topology: operator.declaration.topology()?,
    };
    let offset = answer(format!("the log's host `{log}`"), writer.append(&record))
        .await?
        .context("appending the declaration")?;
    println!("appended {record} at offset {offset}");

    let (store, endpoint) = (&store, &operator.endpoint);
    let observed = holders.iter().map(|(name, id)| {
        Box::pin(async move {
            store
                .observe(closure, endpoint, *id)
                .await
                .with_context(|| format!("object host `{name}`"))?;
            Ok::<_, anyhow::Error>(name)
        })
    });
    let held_by = tokio::time::timeout(HOLD, select_ok(observed))
        .await
        .map_err(|_| anyhow!("no object host took it within {} s", HOLD.as_secs()))
        .and_then(|held| held.map(|(name, _)| name))
        .with_context(|| format!("the declaration at offset {offset} names closure {closure}"))?;
    println!("published {closure}; object host `{held_by}` holds it");
    router.shutdown().await.ok();
    Ok(())
}

/// Opens a writer of the `declaration` topic on the cluster's log, within [`answer`]'s bound, and
/// returns it with the name of the log's host.
async fn writer(operator: &Operator) -> Result<(Writer<Declaration>, Name)> {
    let (log, name) = operator.log()?;
    let writer = answer(format!("the log's host `{name}`"), log.writer()).await??;
    Ok((writer, name))
}

/// Returns each object host that answers on the object store's protocol within [`answer`]'s
/// bound, by name.
async fn reachable(operator: &Operator) -> Result<Vec<(Name, identity::EndpointId)>> {
    let topology = operator.declaration.topology()?;
    let topology = &topology;
    let attempts = topology.roles().object.iter().map(|name| async move {
        let id = topology.hosts()[name].into();
        let host = format!("object host `{name}`");
        let connected = answer(&host, operator.endpoint.connect(id, object::ALPN))
            .await
            .and_then(|connected| connected.with_context(|| host.clone()));
        (name.clone(), id, connected)
    });
    let mut reachable = Vec::new();
    let mut refusals = Vec::new();
    for (name, id, connected) in join_all(attempts).await {
        match connected {
            Ok(_) => reachable.push((name, id)),
            Err(error) => refusals.push(format!("{error:#}")),
        }
    }
    if reachable.is_empty() {
        bail!("no object host answered: {}", refusals.join("; "));
    }
    Ok(reachable)
}

/// Returns the infra directory's place in the user's home when it lies below it: a file placed in
/// that user's home links into it.
fn home(infra: &Path) -> Result<Option<Home>> {
    let Some(user_home) = env::home_dir() else {
        return Ok(None);
    };
    let infra = fs_err::canonicalize(infra)?;
    let Ok(user_home) = fs_err::canonicalize(user_home) else {
        return Ok(None);
    };
    let Some(path) = infra
        .strip_prefix(&user_home)
        .ok()
        .filter(|path| !path.as_os_str().is_empty())
    else {
        return Ok(None);
    };
    let user = env::var("USER").context("expected $USER, the home's user, found none")?;
    let user = UserName::try_from(user).context("reading $USER as the home's user")?;
    Ok(Some(Home::new(user, path)?))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use identity::{Root, Seed};

    use super::*;

    /// lock's fixture infra directory.
    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/lock/tests/fixture")
    }

    /// The root the fixture is locked under: the bytes 0 to 31.
    fn root() -> Seed<Root> {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&path, hex).expect("the seed");
        Seed::<Root>::load(&path).expect("the root")
    }

    // A belmont built outside the flake has no pin, and refuses before it writes anything.
    #[tokio::test]
    async fn a_belmont_without_a_pin_refuses_and_writes_nothing() {
        let infra = tempfile::tempdir().expect("a directory");
        let dir = infra.path().join("clusters/dev");
        fs_err::create_dir_all(&dir).expect("the cluster");
        fs_err::copy(
            fixture().join("clusters/dev/cluster.toml"),
            dir.join("cluster.toml"),
        )
        .expect("the declaration");
        let settings = Settings {
            infra: infra.path().to_owned(),
            seed: infra.path().join("seed"),
            cluster: None,
        };
        fs_err::write(&settings.seed, "07".repeat(32)).expect("a seed");
        let refused = run(&settings).await.expect_err("no pin");
        assert!(refused.to_string().contains("no pin"), "{refused:#}");
        assert!(!dir.join("cluster.lock").exists());
    }

    // With the log's host unreachable, publishing refuses before it appends, naming the host.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unreachable_log_refuses_naming_its_host() {
        let declaration =
            lock::Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
        let operator = Operator::new(declaration, &root())
            .await
            .expect("an endpoint");
        let refused = writer(&operator).await.expect_err("no log");
        assert!(
            refused
                .to_string()
                .contains("the log's host `local-server`"),
            "{refused:#}"
        );
    }
}
