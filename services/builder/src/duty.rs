//! The duty: fold BUILD, derive what is undone, do it. State is two facts'
//! worth of derivation — the newest BUILD, and the latest Deploy per host —
//! so a restarted builder replays and finds nothing due rather than
//! remembering what it did. Per due host the pass runs the one chain:
//! produce (fetch → verify → build → sign → ingest), publish the closure's
//! facts, wait — bounded and reported — until every object host holds the
//! closure, then publish the Deploy, topology forwarded verbatim from the
//! BUILD that carried it.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use belmont_log::{Fact, Fold, Log};
use iroh_blobs::Hash;
use mesh::endpoint::EndpointAddr;
use protocol::{BUILD, Build, CLOSURE, DEPLOY, Deploy, PathInfo, Topology};
use tracing::{info, warn};

use crate::{repo, sign, store, verify};

/// This reader's name at the broker. The fold commits no position — its
/// recovery is the replay — so the name only has to be its own.
const CONSUMER: &str = "builder";

/// What one production run yields: the toplevel the Deploy names, and the
/// whole closure's publishable facts.
pub struct Built {
    pub toplevel: String,
    pub facts: Vec<PathInfo>,
}

/// The chain behind the loop. [`Machinery`] is the real one; the loop's
/// proof substitutes a fake so the fold, the publishes and the durability
/// wait run against a scratch broker with no nix in the sandbox.
pub trait Produce: Send + Sync {
    /// The hosts `revision`'s verified lock declares.
    fn hosts(&self, revision: &str) -> impl Future<Output = Result<Vec<String>>> + Send;
    /// One host's closure at `revision`: built, signed, ingested.
    fn produce(
        &self,
        revision: &str,
        topology: &Topology,
        host: &str,
    ) -> impl Future<Output = Result<Built>> + Send;
}

/// The durability wait's shape: how often to ask, and how long without
/// progress before the pass fails loudly rather than wedging. Progress —
/// the missing count falling — resets the clock, so a big closure on a slow
/// wire is never timed out while it moves; only a stalled one is.
pub struct Wait {
    pub poll: Duration,
    pub stall: Duration,
}

impl Default for Wait {
    fn default() -> Self {
        Wait {
            // The holders pull on replicate's 30s tick; asking faster than
            // once past it only heats the wire.
            poll: Duration::from_secs(10),
            stall: Duration::from_secs(5 * 60),
        }
    }
}

/// What the loop acts through: the mesh it probes on, the store it built
/// into, its own connection for publishing, and the chain.
pub struct Deps<P> {
    pub endpoint: mesh::Endpoint,
    pub store: object::Store,
    /// A log connection of the duty's own — one handle serialises, and the
    /// fold holds the other.
    pub publisher: Log,
    pub produce: P,
    pub wait: Wait,
}

#[derive(Default)]
struct State {
    /// The newest BUILD — an older one is superseded intent, never built.
    build: Option<(u64, Build)>,
    /// The latest Deploy's (offset, revision) per host: what already
    /// happened, read from the log rather than remembered.
    deployed: BTreeMap<String, (u64, String)>,
}

impl State {
    fn build(&mut self, fact: Fact<Build>) {
        if self.build.as_ref().is_none_or(|(at, _)| fact.offset > *at) {
            self.build = Some((fact.offset, fact.message));
        }
    }

    fn deploy(&mut self, fact: Fact<Deploy>) {
        let slot = self.deployed.entry(fact.message.host).or_default();
        if fact.offset >= slot.0 {
            *slot = (fact.offset, fact.message.revision);
        }
    }
}

/// The duty, forever: replay BUILD and DEPLOY, then follow, deriving a pass
/// at the head and on every batch. Owns its log connection and its deps, so
/// the caller spawns it whole. An error — a failed build, a stalled wait —
/// propagates to the caller, whose retry re-derives from a fresh replay;
/// everything already done is skipped by the derivation, not by memory.
pub async fn follow<P: Produce + 'static>(log: Log, deps: Deps<P>) -> Result<()> {
    // The derive is a plain closure returning a boxed future over shared
    // deps: an async closure borrowing the deps trips rustc's higher-ranked
    // Send inference, and this duty must be spawnable. `constrain` spells
    // the lending shape the inference needs.
    fn constrain<F>(f: F) -> F
    where
        F: for<'a> FnMut(
            &'a mut State,
            belmont_log::Wake,
        )
            -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>,
    {
        f
    }
    let deps = std::sync::Arc::new(deps);
    Fold::new(State::default())
        .on::<Build>(BUILD, |state: &mut State, fact| state.build(fact))
        .on::<Deploy>(DEPLOY, |state: &mut State, fact| state.deploy(fact))
        .follow(
            &log,
            CONSUMER,
            None,
            constrain(move |state, _| {
                let deps = deps.clone();
                Box::pin(async move { pass(state, &deps).await })
            }),
        )
        .await
}

/// One pass: every host the newest BUILD's lock declares whose latest
/// Deploy does not carry that revision gets built, published, made durable,
/// and deployed — in declaration order, one at a time; dispatch policy is
/// parked with the builder redesign. The pass reads a snapshot: a BUILD
/// arriving mid-pass supersedes on the next derive, and the pass in flight
/// finishes its host list at the revision it started — convergence comes
/// from the following pass, never from interrupting this one. One host's
/// failure is reported and the rest still deploy; the pass fails at the
/// end, naming every host that did not.
async fn pass<P: Produce>(state: &State, deps: &Deps<P>) -> Result<()> {
    let Some((_, build)) = &state.build else {
        return Ok(());
    };
    let Some(topology) = build.topology.as_ref() else {
        // Malformed intent, not work: nothing renders members without a
        // topology, and erroring would hot-loop the retry on the same fact.
        warn!(
            revision = %repo::short(&build.revision),
            "the newest BUILD carries no topology — nothing derives from it"
        );
        return Ok(());
    };
    let hosts = deps.produce.hosts(&build.revision).await?;
    let mut failed = Vec::new();
    for host in hosts {
        if state
            .deployed
            .get(&host)
            .is_some_and(|(_, deployed)| *deployed == build.revision)
        {
            continue;
        }
        if let Err(e) = deploy(deps, build, topology, &host).await {
            warn!(host = %host, error = format!("{e:#}"), "the host did not deploy");
            failed.push(host);
        }
    }
    if !failed.is_empty() {
        bail!(
            "{} of the lock's hosts did not deploy at {} ({}) — the retry re-derives",
            failed.len(),
            repo::short(&build.revision),
            failed.join(", ")
        );
    }
    Ok(())
}

/// One host's leg of the pass: build, publish the facts, hold the deploy
/// until the closure is durable, publish it.
async fn deploy<P: Produce>(
    deps: &Deps<P>,
    build: &Build,
    topology: &Topology,
    host: &str,
) -> Result<()> {
    info!(host = %host, revision = %repo::short(&build.revision), "building");
    let built = deps
        .produce
        .produce(&build.revision, topology, host)
        .await?;
    for fact in &built.facts {
        deps.publisher.publish(CLOSURE, fact).await?;
    }
    durable(deps, topology, &built).await?;
    deps.publisher
        .publish(
            DEPLOY,
            &Deploy {
                host: host.to_string(),
                closure: built.toplevel.clone(),
                revision: build.revision.clone(),
                // Verbatim from the BUILD: an observer reads what the
                // host was told without replaying BUILD.
                topology: Some(topology.clone()),
            },
        )
        .await?;
    info!(host = %host, closure = %built.toplevel, "deployed");
    Ok(())
}

/// Wait until every object host in the topology holds the whole closure —
/// they pull what the just-published facts name; this only watches. The
/// builder's own store holds everything it built, so it asks the others.
/// Bounded by stall, reported every poll; an unreachable holder counts as
/// lacking everything and is retried, never read as absent.
async fn durable<P>(deps: &Deps<P>, topology: &Topology, built: &Built) -> Result<()> {
    let blobs: Vec<Hash> = built
        .facts
        .iter()
        .map(|fact| {
            Hash::from_str(&fact.blob_hash)
                .map_err(|e| anyhow::anyhow!("blob ref of {}: {e}", fact.store_hash))
        })
        .collect::<Result<_>>()?;
    let holders = object::Peers::among(
        topology
            .object_endpoints()?
            .into_iter()
            .map(EndpointAddr::new),
        deps.endpoint.id(),
    );
    if holders.others().is_empty() {
        return Ok(());
    }
    let mut fewest = usize::MAX;
    let mut moved = Instant::now();
    loop {
        let mut missing = 0;
        for holder in holders.others() {
            missing +=
                match object::probe::absent(&deps.store, &deps.endpoint, holder, &blobs).await {
                    Ok(absent) => absent,
                    Err(e) => {
                        warn!(holder = %holder.id, error = format!("{e:#}"), "holder unreachable");
                        blobs.len()
                    }
                };
        }
        if missing == 0 {
            return Ok(());
        }
        info!(
            missing,
            holders = holders.others().len(),
            "waiting for the closure to be durable"
        );
        if missing < fewest {
            fewest = missing;
            moved = Instant::now();
        } else if moved.elapsed() > deps.wait.stall {
            bail!(
                "object hosts still lack {missing} blobs after {:?} without progress — \
                 the deploy is withheld",
                deps.wait.stall
            );
        }
        tokio::time::sleep(deps.wait.poll).await;
    }
}

/// The real chain: fetch the declared remote at the revision, verify the
/// fetched lock, build the host's toplevel through the one entry, sign it
/// as this host's derived key, ingest it into the local store. The nix
/// invocations block, so they run under `block_in_place` — the object
/// crate's own pattern; the runtime never hosts a build.
pub struct Machinery {
    /// Who this builder is — the credential's word.
    cluster: String,
    host: String,
    host_root: protocol::HostRoot,
    /// The declared remote, rendered from the lock into the duty's config.
    repo: String,
    /// What every member must trust to realise a closure: each builder
    /// host's public signing half. Derived from the seed at compose and
    /// rendered into this duty's config beside the remote — a builder holds
    /// only its own secret, so the other builders' halves reach it the way
    /// the topology does, as the closure's word.
    trusted: Vec<String>,
    store: object::Store,
    /// The pass asks for one revision several times — the host list, then
    /// each host's build; fetch and verify (a staging and a hash) run once
    /// per revision, and the parse is what repeats.
    checkout: std::sync::Mutex<Option<Checkout>>,
}

struct Checkout {
    revision: String,
    fetched: std::path::PathBuf,
    rendered: String,
}

impl Machinery {
    pub fn new(
        cluster: String,
        host: String,
        host_root: protocol::HostRoot,
        repo: String,
        trusted: Vec<String>,
        store: object::Store,
    ) -> Self {
        Machinery {
            cluster,
            host,
            host_root,
            repo,
            trusted,
            store,
            checkout: std::sync::Mutex::new(None),
        }
    }

    /// The revision's tree and verified lock, fetched once.
    fn checkout(&self, revision: &str) -> Result<(std::path::PathBuf, protocol::Lock)> {
        let mut held = self.checkout.lock().expect("checkout cache");
        if let Some(checkout) = held.as_ref()
            && checkout.revision == revision
        {
            return Ok((
                checkout.fetched.clone(),
                protocol::Lock::parse(&checkout.rendered)?,
            ));
        }
        let fetched = repo::fetch(&self.repo, revision)?;
        let lock = verify::verify(&fetched, &self.cluster)?;
        *held = Some(Checkout {
            revision: revision.to_string(),
            fetched: fetched.clone(),
            rendered: lock.to_json()?,
        });
        Ok((fetched, lock))
    }
}

impl Produce for Machinery {
    async fn hosts(&self, revision: &str) -> Result<Vec<String>> {
        let (_, lock) = tokio::task::block_in_place(|| self.checkout(revision))?;
        Ok(lock.hosts.keys().cloned().collect())
    }

    async fn produce(&self, revision: &str, topology: &Topology, host: &str) -> Result<Built> {
        // Every builder host's key rides into what this pass composes, so a
        // cluster with several builders renders one closure whichever of
        // them built it.
        consistent(
            &self.trusted,
            &sign::public_key(&self.host_root, &self.cluster, &self.host),
        )?;
        let toplevel = tokio::task::block_in_place(|| -> Result<_> {
            let (fetched, lock) = self.checkout(revision)?;
            let (jobs, cores) = lock
                .services
                .builder
                .as_ref()
                .map_or((2, 0), |b| (b.jobs, b.cores));
            let toplevel = store::Compose {
                repo: &fetched,
                lock: &lock.to_json()?,
                host,
                topology,
                trusted: &self.trusted,
                jobs,
                cores,
            }
            .build("toplevel")?;
            sign::closure(&self.host_root, &self.cluster, &self.host, &toplevel)?;
            Ok(toplevel)
        })?;
        let facts = object::ingest::closure(&self.store, &toplevel).await?;
        Ok(Built {
            toplevel: toplevel.display().to_string(),
            facts,
        })
    }
}

/// The two derivations of one key, held equal: the seed derived the whole
/// trusted set at compose and rendered it into this duty's config, and the
/// duty derives `own` from its own credential. `own` is in the set exactly
/// when the seed behind the closure is the seed behind the credential — and
/// a closure signed outside its own members' trust is one nothing realises.
fn consistent(trusted: &[String], own: &str) -> Result<()> {
    if !trusted.iter().any(|key| key == own) {
        bail!(
            "this builder signs as `{own}`, which the trusted set its closure carries \
             ({}) does not name — the seed that derived the set and the credential that \
             derived the key are different seeds",
            trusted.join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use protocol::HostRoot;

    use super::*;

    /// The joint the guard watches, in the values it really sees: a
    /// cluster's trusted set is every builder's key, and the builder whose
    /// credential derives one of them is the one that may compose with it.
    #[test]
    fn a_builder_composes_only_with_a_set_holding_its_own_key() {
        let key = |host| sign::public_key(&HostRoot::new([7u8; 32]), "dev", host);
        let (mine, other) = (key("metal"), key("worker"));

        assert!(consistent(&[other.clone(), mine.clone()], &mine).is_ok());
        assert!(consistent(&[other], &mine).is_err());
        assert!(consistent(&[], &mine).is_err());
    }
}
