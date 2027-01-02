//! What a deployment consists of, and how it is published.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs, mem,
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures::{FutureExt as _, StreamExt, TryStreamExt, future, stream};
use jiff::Timestamp;
use locket_core::{
    App, AppName, AppendError, Archive, Argument, Batch, Configuration, Connected, Declared,
    Digest, Encoded, Encrypted, Failed, HostName, Log, Machine, Outcome, Position, Record, Route,
    Saved, SecretKey, Signed, Step, Switched, System, Target, derive_key, is_private, load_into,
};
use locket_net::{Net, Public};
use locket_runtime::{LinkError, Shape, World, begin, link};
use tokio::time::{Instant, timeout};

use crate::{
    diff,
    host::{PARTS, web::Internet},
    key,
    nix::{self, Makes, Nix},
    providers::{self, Provider},
};

/// The contents of an archive that the log does not have.
const ABSENT: [u8; 32] = [0; 32];

type Hosts = BTreeMap<HostName, System>;

/// The locket whose configuration is in this directory.
pub(crate) struct Locket<L> {
    pub(crate) key: SecretKey,
    pub(crate) nix: Nix,
    pub(crate) declared: nix::Configuration,
    pub(crate) log: L,
    pub(crate) providers: Vec<Provider<Internet>>,
}

/// What the log contains.
struct Deployed {
    position: Position,
    /// The current configuration, or an empty one with the number 0.
    configuration: Configuration,
    declared: Declared,
    shapes: BTreeMap<String, Shape>,
}

/// The apps and the public hosts of the next configuration.
#[derive(Default)]
struct Linked {
    declared: Declared,
    worlds: BTreeMap<Digest, World>,
    /// The shapes of the event types that are new.
    shapes: BTreeMap<String, Shape>,
    /// The files of the components.
    components: BTreeMap<Digest, PathBuf>,
    /// The DNS records of the modules.
    records: Vec<serde_json::Value>,
    /// The hosts that build the systems of others.
    builders: BTreeMap<HostName, HostName>,
    /// The new systems, by the machine that builds them.
    derivations: BTreeMap<Option<HostName>, Vec<PathBuf>>,
    /// The ids of the values `saved` that the deployed hosts publish.
    saves: Vec<String>,
}

impl Linked {
    /// Returns the app that decides the steps of the hosts.
    fn decider(&self) -> Option<(&AppName, &App)> {
        let decides = |app: &App| self.worlds[&app.component].publishes.contains_key(Step::TYPE);
        self.declared.apps.iter().find(|(_, app)| decides(app))
    }
}

/// Connects to the log.
pub(crate) async fn open(nix: Nix) -> Result<Locket<impl Log>> {
    let key = key::locket()?;
    let declared = nix.configuration().await?;
    let host = declared.log.hosts[0].clone();
    let net = Net::locket(key.clone(), Public::default()).await?;
    let log = net.log(derive_key(&key, &host.to_string()).public());
    Ok(Locket { key, nix, declared, log, providers: Vec::new() })
}

/// Starts the program that the flake names, connects to the log, and loads the providers, which only
/// print what would change if `shows` is set.
///
/// A log that does not answer can lack the machine of its host, which is then made first.
// r[provider.first]
pub(crate) async fn apply(shows: bool, deletes: &[String]) -> Result<Locket<impl Log>> {
    let mut locket = open(Nix::start_named().await?).await?;
    let Locket { key, nix, declared, .. } = &locket;
    let load = async {
        let all: BTreeMap<_, nix::Provider> = nix.describe("providers").await?;
        nix.build(None, &all.values().map(|it| &it.derivation).collect::<Vec<_>>()).await?;
        providers::load(all, declared, key, shows, deletes).await
    };
    let (providers, answers) = future::try_join(load, locket.answers().map(Ok)).await?;
    locket.providers = providers;
    if answers {
        return Ok(locket);
    }
    if !shows {
        nix::commit("").await?;
    }
    for provider in locket.providers.iter_mut().filter(|it| it.makes == Makes::Machines) {
        provider.run(|_| {}).await?;
        if !provider.lines.is_empty() {
            println!(
                "only the machine of the log host comes before the checks of the configuration"
            );
        }
    }
    locket.wait().await;
    Ok(locket)
}

impl<L: Log> Locket<L> {
    /// Returns whether the log answers within a few seconds.
    async fn answers(&self) -> bool {
        timeout(Duration::from_secs(5), self.log.read(&[], None)).await.is_ok()
    }

    /// Waits until the log answers.
    pub(crate) async fn wait(&self) {
        if !self.answers().await {
            eprintln!("waiting for `{}`, which serves the log", self.declared.log.hosts[0]);
            self.log.read(&[], None).await;
        }
    }

    /// Prints what a deployment would change.
    pub(crate) async fn diff(&mut self) -> Result<()> {
        let mut providers = mem::take(&mut self.providers);
        let checked = async {
            let deployed = self.deployed().await?;
            let checked = self.check(&deployed).await?;
            anyhow::Ok((deployed, checked))
        };
        let started = future::join_all(providers.iter_mut().map(Provider::start));
        let (checked, _) = future::try_join(checked, started.map(Ok)).await?;
        let (deployed, (mut hosts, linked)) = checked;
        self.providers = providers;
        self.make_machines().await?;
        self.build(&mut hosts, &deployed, &linked).await?;
        let Linked { declared, mut worlds, records, builders, saves, .. } = linked;
        for App { component, .. } in deployed.declared.apps.values() {
            if let Some(bytes) = load_into(&self.log, *component, || Ok(Vec::new())).await? {
                worlds.extend(World::of(&bytes).map(|world| (*component, world)));
            }
        }
        let (old, mut boot) = (&deployed.configuration.hosts, BTreeMap::new());
        for (name, System { path, .. }) in &hosts {
            if old.get(name).is_some_and(|old| old.path != *path) {
                boot.insert(name, self.nix.links(builders.get(name), path, &PARTS).await?);
            }
        }
        let mut changes = diff::lines(old, &hosts, |name, old, new| {
            diff::host(old, new, boot.get(name).map_or(&[], Vec::as_slice))
        });
        changes.extend(diff::lines(&deployed.declared.apps, &declared.apps, |_, old, new| {
            diff::app(old, new, &worlds)
        }));
        for line in &changes {
            println!("{line}");
        }
        let open = self.provide(&declared, &records, Makes::Records).await?;
        self.provide(&declared, &records, Makes::Others).await?;
        let mut provided = self.providers.iter().flat_map(|it| &it.lines);
        let events = self.log.read(&[Saved::key(""), Switched::key("")], None).await.events;
        let behind = diff::behind(old.keys(), &events, deployed.configuration.number);
        if changes.is_empty()
            && open.is_none()
            && behind.is_empty()
            && provided.all(|line| line.starts_with('!'))
        {
            println!("no changes");
        }
        for line in behind.into_iter().chain(diff::unsaved(&saves, &events, Timestamp::now())) {
            println!("{line}");
        }
        open.map_or(Ok(()), Err)
    }

    /// Makes the machines of the hosts.
    // r[provider.failed]
    async fn make_machines(&mut self) -> Result<()> {
        let hosts = providers::hosts(&self.log).await;
        for provider in self.providers.iter_mut().filter(|it| it.makes == Makes::Machines) {
            provider.run(|known| known.hosts = Some(hosts.clone())).await?;
        }
        Ok(())
    }

    /// Runs the providers that make `makes`. Returns an error with a public host whose address is not
    /// known, for which no record changes.
    ///
    /// It prints the records that are known if there is no provider of them, or if some are not known.
    // r[provider.address]
    async fn provide(
        &mut self,
        declared: &Declared,
        modules: &[serde_json::Value],
        makes: Makes,
    ) -> Result<Option<anyhow::Error>> {
        let (records, unknown) = providers::records(&self.log, declared, modules).await;
        let known = unknown.is_empty().then(|| serde_json::json!(records).to_string());
        let mut providers = self.providers.iter_mut().filter(|it| it.makes == makes).peekable();
        let open =
            unknown.first().filter(|_| makes == Makes::Records && providers.peek().is_some());
        let shown = makes == Makes::Records && (open.is_some() || providers.peek().is_none());
        for record in records.iter().filter(|_| shown) {
            println!("  {}", providers::line(record));
        }
        for provider in providers {
            provider.run(|it| it.records.clone_from(&known)).await?;
        }
        Ok(open.map(|host| {
            anyhow!(
                "the public host `{host}` has no IPv4 address yet, so no record changes: try again"
            )
        }))
    }

    /// Deploys the configuration, and prints the outcome of each host. Fails if one has not switched.
    pub(crate) async fn deploy(&mut self, deletes: &[String]) -> Result<ExitCode> {
        let deployed = self.deployed().await?;
        let commit = nix::commit(&deployed.configuration.commit).await?;
        let (mut hosts, linked) = self.check(&deployed).await?;
        self.make_machines().await?;
        self.build(&mut hosts, &deployed, &linked).await?;
        self.store(&mut hosts, &deployed, &linked).await?;
        // The log has everything, and a host that switches can end its connection.
        self.nix.release();
        let Linked { declared, records, .. } = &linked;

        let number = deployed.configuration.number + 1;
        let next = Configuration { number, hosts, declared: Encoded::new(declared), commit };
        // A public host orders the certificate of a new name as soon as it has the configuration.
        let named = self.provide(declared, records, Makes::Records).await;
        let position = self.publish(&next, &linked).await?;
        println!("deployment {number}");
        let succeeded = self.follow(position, &next, &linked, |line| println!("{line}")).await;
        if named?.is_some()
            && let Some(error) = self.provide(declared, records, Makes::Records).await?
        {
            return Err(error);
        }
        self.provide(declared, records, Makes::Others).await?;
        let lines: Vec<_> = self.providers.iter().flat_map(|it| &it.lines).collect();
        for id in deletes {
            let is_deleted = lines.contains(&&format!("- {id}"));
            ensure!(is_deleted, "`{id}` was not deleted: it is declared, or does not exist");
        }
        Ok(u8::from(!succeeded).into())
    }

    /// Publishes the configuration, the shapes, and the state with which the apps begin.
    ///
    /// # Errors
    ///
    /// Returns an error if the log has another configuration than the previous one.
    async fn publish(&self, next: &Configuration, linked: &Linked) -> Result<Position> {
        let signed = Signed::new(next, &self.key);
        loop {
            let deployed = self.deployed().await?;
            ensure!(
                deployed.configuration.number + 1 == next.number,
                "another deployment was published in the meantime: run `locket deploy` again"
            );
            let mut batch = Batch::after(deployed.position);
            begin(&self.log, &mut batch, &linked.declared.apps, &linked.worlds).await;
            batch.publish("", Some(&signed));
            // r[event.shape]
            for (ty, shape) in &linked.shapes {
                batch.publish(ty, Some(shape));
            }
            match self.log.append(batch).await {
                Err(AppendError::Conflict) => {}
                appended => return Ok(appended?),
            }
        }
    }

    async fn deployed(&self) -> Result<Deployed> {
        let types = [Signed::<Configuration>::key(""), Shape::key("")];
        let page = self.log.read(&types, None).await;
        let (hosts, declared) = (BTreeMap::new(), Encoded::new(&Declared::default()));
        let mut configuration = Configuration { number: 0, hosts, declared, commit: String::new() };
        let mut shapes = BTreeMap::new();
        for event in &page.events {
            if let Ok(Some(signed)) = event.decode::<Signed<Configuration>>() {
                configuration = signed.verify(&self.key.public())?;
            } else if let Some(shape) = event.decode::<Shape>()? {
                shapes.insert(event.key.id(), shape);
            }
        }
        // Another release can encode this part in another way.
        let declared = configuration.declared.decode().unwrap_or_else(|error| {
            eprintln!("the apps of deployment {} can't be read: {error}", configuration.number);
            Declared::default()
        });
        Ok(Deployed { position: page.position, configuration, declared, shapes })
    }

    /// Evaluates and links the configuration, whose new systems are not built yet.
    async fn check(&self, deployed: &Deployed) -> Result<(Hosts, Linked)> {
        // Each host is evaluated by a process of its own.
        let hosts = self.declared.hosts.keys().map(async |host| {
            anyhow::Ok((host.clone(), self.nix.describe(&format!("hosts.{host}")).await?))
        });
        let apps = self.nix.describe("apps");
        let (hosts, apps) = future::try_join(future::try_join_all(hosts), apps).await?;
        let routes = routes(&hosts, &apps)?;
        // A host whose system is deployed keeps it.
        let old = &deployed.configuration.hosts;
        let components = apps.values().map(|app: &nix::App| &app.derivation);
        self.nix.build(None, &components.collect::<Vec<_>>()).await?;
        let mut linked = self.link(deployed, apps)?;
        linked.declared.routes = routes;
        let public = hosts.iter().filter(|(_, host)| host.public);
        linked.declared.public = public.map(|(name, _)| name.clone()).collect();
        linked.declared.mirrors.clone_from(&self.declared.log.mirrors);

        let mut systems = BTreeMap::new();
        for (name, nix::Host { path, derivation, secrets, records, saves, .. }) in hosts {
            linked.records.extend(records);
            linked.saves.extend(saves.into_iter().filter(|_| old.contains_key(&name)));
            let key = self.host(&name);
            let secrets = secrets.into_iter().map(|(name, secret)| {
                let value = key::value(&name, &secret.source, &self.declared, &self.key)?;
                Ok((name, Encrypted::new(&value, &key)))
            });
            let secrets = secrets.collect::<Result<_>>()?;
            let system = if let Some(system) = old.get(&name).filter(|it| it.path == path) {
                System { secrets, ..system.clone() }
            } else {
                let builder = self.builder(&name, old).await?;
                linked.derivations.entry(builder.clone()).or_default().push(derivation);
                linked.builders.extend(builder.map(|builder| (name.clone(), builder)));
                let (cached, archives) = (Vec::new(), Vec::new());
                System { id: key.public(), path, cached, archives, secrets }
            };
            systems.insert(name, system);
        }
        Ok((systems, linked))
    }

    /// Builds the new systems. A host that builds one can have a machine only now.
    async fn build(&self, hosts: &mut Hosts, deployed: &Deployed, linked: &Linked) -> Result<()> {
        for (builder, derivations) in &linked.derivations {
            self.nix.build(builder.as_ref(), &derivations.iter().collect::<Vec<_>>()).await?;
        }
        let old = &deployed.configuration.hosts;
        let archives = old.values().flat_map(|host| &host.archives);
        let known: HashMap<_, _> = archives.map(|it| (&it.path, it.contents)).collect();
        for (name, system) in hosts {
            if old.get(name).is_some_and(|old| old.path == system.path) {
                continue;
            }
            let builder = linked.builders.get(name);
            let (archives, cached) = self.nix.closure(builder, &system.path).await?;
            let contents = |path: &_| known.get(path).copied().unwrap_or(ABSENT.into());
            let archive = |path| Archive { contents: contents(&path), path };
            system.archives = archives.into_iter().map(archive).collect();
            system.cached = cached;
        }
        Ok(())
    }

    /// Returns the host that builds the system of `name`, or `None` if this machine does.
    // r[deploy.platform]
    async fn builder(&self, name: &HostName, old: &Hosts) -> Result<Option<HostName>> {
        let platform = &self.declared.hosts[name].platform;
        if *platform == Nix::platform() {
            return Ok(None);
        }
        let connected = self.log.read(&[Connected::key("")], None).await.events;
        let connected: BTreeSet<_> = connected.iter().map(|event| event.key.id()).collect();
        let hosts = self.declared.hosts.iter().filter(|(_, host)| host.platform == *platform);
        // The log does not say whether a host that is new is connected.
        let hosts = hosts.map(|(host, _)| (!connected.contains(&host.to_string()), host));
        let hosts = hosts.filter(|(is_absent, host)| !is_absent || !old.contains_key(host));
        let is_log_host = |host| self.declared.log.hosts.contains(host);
        let host = hosts.min_by_key(|(is_absent, host)| (*is_absent, is_log_host(*host)));
        let (_, host) = host.with_context(|| {
            format!(
                "`{name}` has the platform `{platform}`, and no host with this platform is \
                 connected: deploy from a machine that has it"
            )
        })?;
        Ok(Some(host.clone()))
    }

    /// Returns the key of a host.
    fn host(&self, name: &HostName) -> SecretKey {
        derive_key(&self.key, &name.to_string())
    }

    /// Finds a source for each import of the apps.
    // r[deploy.linked]
    fn link(&self, deployed: &Deployed, described: BTreeMap<AppName, nix::App>) -> Result<Linked> {
        let (mut next, mut linked) = (Linked::default(), BTreeMap::new());
        for (name, app) in described {
            let component = fs::read(&app.component).with_context(|| format!("app `{name}`"))?;
            let world = World::of(&component)
                .map_err(|error| anyhow!("app `{name}`: its package is not an app: {error}"))?;
            let arguments = self.arguments(&name, &app)?;
            let component = Digest::from(blake3::hash(&component));
            next.components.insert(component, app.component);
            next.worlds.insert(component, world.clone());
            linked.insert(name.clone(), (world, arguments.clone()));
            next.declared.apps.insert(name, App { hosts: app.hosts, component, arguments });
        }
        next.shapes = link(&linked, &deployed.shapes).map_err(|errors| {
            anyhow!(errors.iter().map(LinkError::to_string).collect::<Vec<_>>().join("\nerror: "))
        })?;
        Ok(next)
    }

    /// Returns the arguments of an app. A setting with a secret is the origin of an account.
    fn arguments(&self, name: &AppName, app: &nix::App) -> Result<BTreeMap<String, Argument>> {
        if let Some(it) = app.secrets.keys().find(|it| !app.settings.contains_key(*it)) {
            bail!("app `{name}` has `apps/{name}/{it}.secret`: set `{it}` to its origin");
        }
        let arguments = app.settings.iter().map(|(setting, value)| {
            let text = match value {
                nix::Setting::Text(text) => text,
                nix::Setting::Root { root } => {
                    return Ok((setting.clone(), Argument::Root(root.clone())));
                }
            };
            let Some(file) = app.secrets.get(setting) else {
                return Ok((setting.clone(), Argument::Setting(text.clone())));
            };
            let token = key::unseal(file, &format!("apps/{name}/{setting}.secret"), &self.key)?;
            let encrypt = |host| Encrypted::new(&token, &self.host(host));
            let token = app.hosts.iter().map(|host| (host.clone(), encrypt(host))).collect();
            Ok((setting.clone(), Argument::Account { origin: text.clone(), token }))
        });
        arguments.collect()
    }

    /// Stores the archives and the components that the log does not have.
    async fn store(&self, hosts: &mut Hosts, deployed: &Deployed, linked: &Linked) -> Result<()> {
        for (digest, path) in &linked.components {
            if !deployed.declared.apps.values().any(|app| app.component == *digest) {
                self.log.store(&fs::read(path)?[..]).await?;
            }
        }
        let archives = hosts.iter_mut().flat_map(|(host, system)| {
            system.archives.iter_mut().map(move |archive| (linked.builders.get(host), archive))
        });
        let archives: Vec<_> = archives.filter(|(_, it)| it.contents == ABSENT.into()).collect();
        let paths = archives.iter().map(|(builder, it)| (it.path.clone(), *builder));
        let store = async |(path, builder): (PathBuf, _)| {
            let digest = self.log.store(self.nix.export(builder, &path).await?).await?;
            anyhow::Ok((path, digest))
        };
        let stored =
            stream::iter(paths.collect::<BTreeMap<_, _>>()).map(store).buffer_unordered(16);
        let stored: HashMap<_, _> = stored.try_collect().await?;
        for (_, archive) in archives {
            archive.contents = stored[&archive.path];
        }
        Ok(())
    }

    /// Prints the outcome of each host, and returns whether all have switched.
    ///
    /// It does not wait for the hosts that are offline.
    async fn follow(
        &self,
        start: Position,
        next: &Configuration,
        linked: &Linked,
        print: impl Fn(String),
    ) -> bool {
        let (mut after, time) = (start, Instant::now());
        let mut hosts: BTreeSet<_> = next.hosts.keys().map(HostName::to_string).collect();
        let width = hosts.iter().map(String::len).max().unwrap_or(0);
        let connected = self.log.read(&[Connected::key("")], None).await.events;
        let is_online = |host: &String| connected.iter().any(|event| event.key.id() == *host);
        for host in hosts.extract_if(.., |host| !is_online(host)) {
            print(format!("  {host:width$}  offline, switches when it connects"));
        }
        let decider = linked.decider().map(|(app, _)| app);
        let failed = decider.map(|app| Failed::key(format_args!("{app}/{}", Machine::TYPE)));
        let keys = failed.into_iter().chain([Switched::key("")]).collect::<Vec<_>>();
        let (mut pending, mut succeeded) = (BTreeSet::new(), true);
        // A host that is pending can stay so for days.
        while !hosts.is_subset(&pending) {
            let page = self.log.read(&keys, Some(after)).await;
            after = page.position;
            for event in page.events {
                if let (Some(app), Ok(Some(Failed { reason }))) = (decider, event.decode()) {
                    print(format!("app `{app}` has failed, so no host switches: {reason}"));
                    return false;
                }
                let (host, seconds) = (event.key.id(), time.elapsed().as_secs());
                let Ok(Some(Switched { number, outcome })) = event.decode() else { continue };
                if number < next.number || !hosts.contains(&host) {
                    continue;
                }
                let text = match &outcome {
                    Outcome::Switched => format!("switched  {seconds} s"),
                    Outcome::Pending => "reboots when nobody is logged in".to_owned(),
                    Outcome::Failed(why) => format!("failed to switch  {seconds} s: {why}"),
                    Outcome::CameBack(why) => {
                        format!("came back to its previous system  {seconds} s: {why}")
                    }
                };
                print(format!("  {host:width$}  {text}"));
                if outcome == Outcome::Pending {
                    pending.insert(host);
                } else {
                    hosts.remove(&host);
                    succeeded &= outcome == Outcome::Switched;
                }
            }
        }
        succeeded
    }
}

/// Returns what answers at each address: an app, or a service of a module.
fn routes(
    hosts: &[(HostName, nix::Host)],
    apps: &BTreeMap<AppName, nix::App>,
) -> Result<BTreeMap<String, Route>> {
    let apps = apps.iter().filter_map(|(name, app)| {
        let target = Target::App(name.clone());
        let nix::Setting::Text(address) = app.settings.get("address")? else { return None };
        Some((address, Route { hosts: app.hosts.clone(), target }))
    });
    let services = hosts.iter().flat_map(|(name, host)| {
        let route =
            |target: &Target| Route { hosts: [name.clone()].into(), target: target.clone() };
        host.addresses.iter().map(move |(address, target)| (address, route(target)))
    });
    let owner = |Route { hosts, target }: &Route| match target {
        Target::App(name) => format!("app `{name}`"),
        Target::Port(port) | Target::Tls(port) => {
            let host = hosts.first().map_or_default(HostName::to_string);
            format!("port {port} of host `{host}`")
        }
    };
    let mut routes = BTreeMap::new();
    for (address, route) in apps.chain(services) {
        ensure!(
            hosts.iter().any(|(_, host)| host.public) || is_private(address),
            "{} has the address `{address}`, and no host is public: set `public = true` on a host",
            owner(&route)
        );
        if let Some(other) = routes.insert(address.clone(), route.clone()) {
            let (one, other) = (owner(&other), owner(&route));
            bail!("{one} and {other} have the address `{address}`: change one of them");
        }
    }
    // r[proxy.tls]
    for (address, route) in routes.iter().filter(|(_, it)| matches!(it.target, Target::Tls(_))) {
        ensure!(
            !address.contains('/') && !is_private(address),
            "{} has its own certificate at `{address}`: use a public name without a path",
            owner(route)
        );
        let below = format!("{address}/");
        if let Some((other, route)) = routes.iter().find(|(other, _)| other.starts_with(&below)) {
            bail!(
                "{} has the address `{other}`, and a service with its own certificate has \
                 `{address}`: change one of them",
                owner(route)
            );
        }
    }
    Ok(routes)
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, path::Path};

    use locket_core::{Author, Blob, Command, Credential, Handled, Request, publish};
    use locket_log::{Local, Store, storage};
    use serde_json::json;

    use super::*;
    use crate::host::simulation::COMPONENTS;

    /// The smallest component.
    const COMPONENT: &[u8] = b"\0asm\x0d\0\x01\0";

    async fn locket() -> Locket<Local> {
        let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
        let declared =
            r#"{ "log": { "hosts": ["server"], "storage": "", "mirrors": [] }, "hosts": {} }"#;
        let declared = serde_json::from_str(declared).unwrap();
        let nix = Nix::new().unwrap();
        let log = store.log(Author::Locket);
        Locket { key: SecretKey::generate(), nix, declared, log, providers: Vec::new() }
    }

    fn apps(directory: &Path, settings: &str, secrets: &str) -> BTreeMap<AppName, nix::App> {
        let component = directory.join("app.wasm");
        fs::write(&component, COMPONENT).unwrap();
        let app = format!(
            r#"{{ "blog": {{ "hosts": ["server"], "component": {component:?}, "derivation": "",
                "settings": {settings}, "secrets": {secrets} }} }}"#
        );
        serde_json::from_str(&app).unwrap()
    }

    #[tokio::test]
    async fn a_deployment_sets_the_state_with_which_the_apps_begin() {
        let locket = locket().await;
        let component = locket.log.store(COMPONENT).await.unwrap();
        let configuration = |number, apps: &[&str]| {
            let mail = Argument::Account { origin: String::new(), token: BTreeMap::new() };
            let machine = Argument::Root("server".parse().unwrap());
            let arguments = [("mail".into(), mail), ("machine".into(), machine)].into();
            let app = App { hosts: BTreeSet::new(), component, arguments };
            let apps = apps.iter().map(|name| (name.parse().unwrap(), app.clone())).collect();
            let declared = Encoded::new(&Declared { apps, ..Declared::default() });
            Configuration { number, hosts: BTreeMap::new(), declared, commit: String::new() }
        };
        let publish = async |next: &Configuration, types: &[&str]| {
            let mut world = World::of(COMPONENT).unwrap();
            let shape = &Shape::core()["switched@1"];
            world.handles = types.iter().map(|ty| ((*ty).to_owned(), shape.clone())).collect();
            let (declared, worlds) = (next.declared.decode().unwrap(), [(component, world)].into());
            locket.publish(next, &Linked { declared, worlds, ..Linked::default() }).await
        };
        let states = async || {
            let effects = [Request::key(""), Command::key("")];
            let states = [effects, [Handled::key(""), Failed::key("")]].concat();
            let events = locket.log.read(&states, None).await.events;
            events.iter().map(|event| event.key.to_string()).collect::<BTreeSet<_>>()
        };
        publish(&configuration(1, &["blog", "shop"]), &["order@1", "sale@1"]).await.unwrap();
        let begun = ["blog/order@1", "blog/sale@1", "shop/order@1", "shop/sale@1"];
        assert_eq!(states().await, begun.map(|id| format!("handled@1/{id}")).into());

        let mut batch = Batch::after(locket.log.read(&[], None).await.position);
        let (method, path) = ("POST".to_owned(), "/".to_owned());
        let body = Blob { digest: locket.log.store(&[][..]).await.unwrap(), size: 0 };
        let request = Request { method, path, headers: Vec::new(), body };
        let command = Command { program: "true".into(), arguments: Vec::new(), input: Vec::new() };
        for app in ["blog", "shop"] {
            batch.publish(format_args!("{app}/order@1"), Some(&Handled { position: Some(1) }));
            batch.publish(format_args!("{app}/mail/1"), Some(&request));
            batch.publish(format_args!("{app}/former/1"), Some(&request));
            batch.publish(format_args!("{app}/server/1"), Some(&command));
            batch.publish(format_args!("{app}/former/1"), Some(&command));
            batch.publish(app, Some(&Failed { reason: String::new() }));
            batch.publish(format_args!("{app}/server"), Some(&Failed { reason: String::new() }));
        }
        locket.log.append(batch).await.unwrap();

        publish(&configuration(2, &["shop"]), &["order@1", "stock@1"]).await.unwrap();
        let left = [
            "command@1/shop/server/1",
            "handled@1/shop/order@1",
            "handled@1/shop/stock@1",
            "request@1/shop/mail/1",
        ];
        assert_eq!(states().await, left.map(str::to_owned).into());
        let page = locket.log.read(&[Handled::key("shop/order@1")], None).await;
        assert_eq!(page.events[0].decode().unwrap(), Some(Handled { position: Some(1) }));
        assert!(publish(&configuration(2, &[]), &[]).await.is_err(), "the number is taken");
    }

    /// Links the app `switch`, whose component is in `directory`.
    async fn with_switch(locket: &Locket<Local>, directory: &Path) -> Linked {
        let component = directory.join("switch.wasm");
        fs::write(&component, &COMPONENTS[0]).unwrap();
        let app = json!({
            "hosts": ["server"], "component": component, "derivation": "", "settings": {},
            "secrets": {},
        });
        let apps = [("switch".parse().unwrap(), serde_json::from_value(app).unwrap())].into();
        locket.link(&locket.deployed().await.unwrap(), apps).unwrap()
    }

    // r[deploy.platform]
    #[tokio::test]
    async fn a_system_is_built_on_a_host_of_its_platform() {
        let mut locket = locket().await;
        let hosts = ["laptop", "log", "mail", "new", "web"].map(|name| (name, "other-linux"));
        let this = Nix::platform();
        let hosts = hosts.into_iter().chain([("mac", "other-darwin"), ("this", &this)]);
        let hosts = hosts.map(|(name, platform)| (name, json!({ "platform": platform })));
        let declared = json!({
            "log": { "hosts": ["log"], "storage": "", "mirrors": [] },
            "hosts": hosts.collect::<BTreeMap<_, _>>(),
        });
        locket.declared = serde_json::from_value(declared).unwrap();
        let system = System {
            id: locket.key.public(),
            path: "/nix/store/system".into(),
            cached: Vec::new(),
            archives: Vec::new(),
            secrets: BTreeMap::new(),
        };
        let old = ["laptop", "log", "mac", "mail", "web"];
        let old = old.map(|name| (name.parse().unwrap(), system.clone())).into();
        let connect = async |hosts: &[&str]| {
            let hosts = hosts.iter().map(|host| ((*host).to_owned(), Connected::Connected));
            publish(&locket.log, "", hosts.collect()).await;
        };
        let builder = async |name: &str| {
            let builder = locket.builder(&name.parse().unwrap(), &old).await;
            builder.map(|host| host.map(|host| host.to_string()))
        };

        assert_eq!(builder("this").await.unwrap(), None);
        connect(&["log", "mail", "web"]).await;
        assert_eq!(builder("laptop").await.unwrap().unwrap(), "mail");
        connect(&["log"]).await;
        assert_eq!(builder("web").await.unwrap().unwrap(), "log");
        connect(&[]).await;
        assert_eq!(builder("web").await.unwrap().unwrap(), "new");
        assert_eq!(
            builder("mac").await.unwrap_err().to_string(),
            "`mac` has the platform `other-darwin`, and no host with this platform is connected: \
             deploy from a machine that has it"
        );
    }

    // r[deploy.linked]
    #[tokio::test]
    async fn a_mistake_says_what_to_set() {
        let (locket, directory) = (locket().await, tempfile::tempdir().unwrap());
        let deployed = locket.deployed().await.unwrap();
        let file = directory.path().join("mail.secret");
        fs::write(&file, "x").unwrap();
        let secrets = format!(r#"{{ "mail": {file:?} }}"#);
        let error = |settings, secrets| {
            let linked = locket.link(&deployed, apps(directory.path(), settings, secrets));
            linked.err().map_or_default(|error| format!("{error:#}"))
        };

        assert_eq!(error("{}", "{}"), "");
        assert_eq!(
            error(r#"{ "a": "1", "b": "2" }"#, "{}"),
            "app `blog` has no parameter `a`\nerror: app `blog` has no parameter `b`"
        );
        assert_eq!(
            error("{}", &secrets),
            "app `blog` has `apps/blog/mail.secret`: set `mail` to its origin"
        );
        assert_eq!(
            error(r#"{ "mail": "https://example.org" }"#, &secrets),
            "`apps/blog/mail.secret` is not encrypted for this locket: write it with \
             `locket secret seal`"
        );
    }

    #[test]
    fn an_address_has_one_owner_and_a_public_host_if_it_is_public() {
        let error = |apps: &[(&str, &str)], service: Option<(&str, Target)>, public: bool| {
            let app = |(name, address): &(&str, &str)| {
                let app = json!({
                    "hosts": ["server"], "component": "", "derivation": "", "secrets": {},
                    "settings": { "address": address },
                });
                (name.parse().unwrap(), serde_json::from_value(app).unwrap())
            };
            let addresses = service.map(|(address, target)| (address.to_owned(), target));
            let host = json!({
                "path": "", "secrets": {}, "derivation": "", "public": public, "records": [], "saves": [],
                "addresses": addresses.into_iter().collect::<BTreeMap<_, _>>(),
            });
            let host = ("server".parse().unwrap(), serde_json::from_value(host).unwrap());
            let routes = routes(&[host], &apps.iter().map(app).collect());
            routes.err().map_or_default(|error| error.to_string())
        };
        let (blog, shop) = (("blog", "example.org"), ("shop", "example.org"));
        let service = || Some(("example.org", Target::Port(8080)));

        assert_eq!(error(&[blog, ("shop", "example.org/shop")], None, true), "");
        assert_eq!(
            error(
                &[("notes", "notes.localhost")],
                Some(("localhost/mail", Target::Port(8080))),
                false
            ),
            ""
        );
        assert_eq!(
            error(&[blog, shop], None, true),
            "app `blog` and app `shop` have the address `example.org`: change one of them"
        );
        assert_eq!(
            error(&[blog], service(), true),
            "app `blog` and port 8080 of host `server` have the address `example.org`: \
             change one of them"
        );
        assert_eq!(
            error(&[blog], None, false),
            "app `blog` has the address `example.org`, and no host is public: \
             set `public = true` on a host"
        );
        assert!(
            error(&[], service(), false).starts_with("port 8080 of host `server` has the address")
        );

        // r[proxy.tls]
        let tls = |address| Some((address, Target::Tls(8443)));
        assert_eq!(error(&[blog], tls("mail.example.org"), true), "");
        for address in ["mail.example.org/a", "mail.localhost"] {
            assert_eq!(
                error(&[blog], tls(address), true),
                format!(
                    "port 8443 of host `server` has its own certificate at `{address}`: \
                     use a public name without a path"
                )
            );
        }
        assert_eq!(
            error(&[("shop", "example.org/shop")], tls("example.org"), true),
            "app `shop` has the address `example.org/shop`, and a service with its own \
             certificate has `example.org`: change one of them"
        );
    }

    // r[guest.credential]
    #[tokio::test]
    async fn a_host_has_the_credential_of_its_guest() {
        let mut locket = locket().await;
        let declared = json!({
            "log": { "hosts": ["laptop"], "storage": "", "mirrors": [] },
            "hosts": { "vm": { "platform": "" } },
        });
        locket.declared = serde_json::from_value(declared).unwrap();
        let source = serde_json::from_value(json!({ "credential": "vm" })).unwrap();
        let value = key::value("guests/vm", &source, &locket.declared, &locket.key).unwrap();
        let credential: Credential = serde_json::from_slice(&value).unwrap();
        let vm = "vm".parse().unwrap();
        assert_eq!(credential.key.public(), locket.host(&vm).public());
        assert_eq!(credential.name, vm);
    }

    #[tokio::test]
    async fn a_token_is_encrypted_for_each_host_of_the_app() {
        let (locket, directory) = (locket().await, tempfile::tempdir().unwrap());
        let file = directory.path().join("mail.secret");
        fs::write(&file, Encrypted::new(b"token", &locket.key).to_string()).unwrap();
        let (settings, secrets) =
            (r#"{ "mail": "https://example.org" }"#, format!(r#"{{ "mail": {file:?} }}"#));
        let (name, app) = apps(directory.path(), settings, &secrets).pop_first().unwrap();
        let mut arguments = locket.arguments(&name, &app).unwrap();

        let Some(Argument::Account { origin, token }) = arguments.remove("mail") else { panic!() };
        assert_eq!(origin, "https://example.org");
        let server = "server".parse().unwrap();
        assert_eq!(**token[&server].decrypt(&locket.host(&server)).unwrap(), *b"token");
    }

    #[tokio::test]
    async fn the_outcome_of_each_host_that_is_online_is_printed() {
        let (locket, directory) = (locket().await, tempfile::tempdir().unwrap());
        let linked = with_switch(&locket, directory.path()).await;
        let start = locket.deployed().await.unwrap();
        let system = System {
            id: locket.key.public(),
            path: "/nix/store/system".into(),
            cached: Vec::new(),
            archives: Vec::new(),
            secrets: BTreeMap::new(),
        };
        let names = ["laptop", "mail", "server", "web"];
        let hosts = names.map(|name| (name.parse().unwrap(), system.clone())).into();
        let next = Configuration { number: 2, hosts, ..start.configuration };
        let mut batch = Batch::after(start.position);
        for host in ["mail", "server", "web"] {
            batch.publish(host, Some(&Connected::Connected));
        }
        let after = locket.log.append(batch).await.unwrap();
        let publish = async |host, number, outcome| {
            let log = locket.log.ordered();
            let mut batch = Batch::after(log.read(&[], None).await.position);
            batch.publish(host, Some(&Switched { number, outcome }));
            log.append(batch).await.unwrap();
        };

        let lines = RefCell::new(Vec::new());
        let print = |line| lines.borrow_mut().push(line);
        let (succeeded, ()) = tokio::join!(locket.follow(after, &next, &linked, print), async {
            publish("server", 1, Outcome::Failed("late".into())).await;
            publish("mail", 2, Outcome::Pending).await;
            publish("web", 2, Outcome::Pending).await;
            publish("mail", 2, Outcome::CameBack("no boot".into())).await;
            publish("server", 2, Outcome::Switched).await;
        });
        assert!(!succeeded);
        let expected = [
            "  laptop  offline, switches when it connects",
            "  mail    reboots when nobody is logged in",
            "  web     reboots when nobody is logged in",
            "  mail    came back to its previous system  0 s: no boot",
            "  server  switched  0 s",
        ];
        assert_eq!(lines.take(), expected);

        let failed = Failed { reason: "a defect".into() };
        let after = locket.log.read(&[], None).await.position;
        let mut batch = Batch::after(after);
        batch.publish(format_args!("switch/{}", Machine::TYPE), Some(&failed));
        let failed = locket.log.append(batch);
        let (succeeded, _) = tokio::join!(locket.follow(after, &next, &linked, print), failed);
        assert!(!succeeded);
        let expected = "app `switch` has failed, so no host switches: a defect";
        assert_eq!(lines.into_inner().last().unwrap(), expected);
    }

    // r[deploy.outcome]
    #[tokio::test]
    async fn a_line_names_each_host_that_has_not_switched() {
        let log = locket().await.log;
        let mut batch = Batch::after(log.read(&[], None).await.position);
        let red = "\x1b[1;31merror: permission denied\x1b[0m\nApps could not be updated".to_owned();
        for (host, number, outcome) in [
            ("laptop", 2, Outcome::Failed(red)),
            ("mail", 2, Outcome::CameBack("no boot".into())),
            ("server", 2, Outcome::Switched),
            ("vm", 1, Outcome::Switched),
            ("web", 2, Outcome::Pending),
        ] {
            batch.publish(host, Some(&Switched { number, outcome }));
        }
        log.append(batch).await.unwrap();
        let events = log.read(&[Switched::key("")], None).await.events;
        let hosts = ["laptop", "mail", "new", "server", "vm", "web"].map(|it| it.parse().unwrap());
        let expected = [
            "! laptop       failed to switch: error: permission denied",
            "! mail         came back to its previous system: no boot",
            "! new          has not switched yet",
            "! vm           has not switched yet",
            "! web          reboots when nobody is logged in",
        ];
        assert_eq!(diff::behind(hosts.iter(), &events, 2), expected);
    }
}
