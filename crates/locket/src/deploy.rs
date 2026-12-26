//! What a deployment consists of, and how it is published.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    pin::pin,
    process::ExitCode,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures::{StreamExt, TryStreamExt, future, stream};
use locket_core::{
    self as core, Address, App, AppName, Archive, Argument, Batch, Configuration, Connected,
    Declared, Digest, Encoded, Encrypted, HostName, Key, Log, Outcome, Position, SecretKey, Signed,
    Switched, System, derive_key,
};
use locket_net::{Net, Public};
use locket_runtime::{LinkError, Shape, World, link};
use serde_json::Value;
use tokio::time::{Instant, timeout};

use crate::{
    diff, key, nix,
    providers::{account, google_cloud, line, records},
};

/// The contents of an archive that the log does not have.
const ABSENT: [u8; 32] = [0; 32];

type Hosts = BTreeMap<HostName, System>;

/// The locket whose configuration is in this directory.
pub(crate) struct Locket<L> {
    pub(crate) key: SecretKey,
    pub(crate) declared: nix::Configuration,
    pub(crate) log: L,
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
    /// The components that the log does not have.
    components: Vec<PathBuf>,
    /// The records of the modules.
    records: Vec<Value>,
}

/// Creates a client of the log, which connects when it is used.
pub(crate) async fn open() -> Result<Locket<impl Log>> {
    let (key, declared) = (key::locket()?, nix::configuration().await?);
    let (net, host) = (Net::locket(key.clone(), Public).await?, &declared.log.hosts[0]);
    let log = net.log(derive_key(&key, &host.to_string()).public());
    Ok(Locket { key, declared, log })
}

impl<L: Log> Locket<L> {
    /// Waits until the log answers.
    pub(crate) async fn connect(&self) {
        if timeout(Duration::from_secs(5), self.log.read(&[], None)).await.is_err() {
            eprintln!("waiting for `{}`, which serves the log", self.declared.log.hosts[0]);
            self.log.read(&[], None).await;
        }
    }

    /// Makes the machines and the storage of the log, or prints what would change.
    async fn machines(&self, shows: bool) -> Result<()> {
        let Some(google_cloud) = &self.declared.google_cloud else { return Ok(()) };
        let token = google_cloud::token(&self.token("google-cloud.secret")?).await?;
        let credential = |host: &HostName| key::credential(host.clone(), &self.declared, &self.key);
        google_cloud.apply(&account(token, shows), &self.declared.log.storage, credential).await
    }

    /// Makes the records of the apps and of `modules`, or prints what would change.
    async fn names(&self, declared: &Declared, modules: &[Value], shows: bool) -> Result<()> {
        let public = declared.public.keys().map(HostName::to_string).collect();
        let records = records(declared, modules, &self.addresses(&public, shows).await);
        let Some(cloudflare) = &self.declared.cloudflare else {
            for record in &records {
                println!("  {}", line(record));
            }
            return Ok(());
        };
        let account = account(self.token("cloudflare.secret")?, shows);
        cloudflare.apply(&account, &records).await
    }

    /// Returns the known addresses of the hosts `public`.
    ///
    /// Unless `shows` is set, it waits for that of each host that is connected.
    async fn addresses(&self, public: &BTreeSet<String>, shows: bool) -> Vec<Address> {
        let keys = [Key::of::<Address>(""), Key::of::<Connected>("")];
        let (mut missing, mut addresses) = (BTreeSet::new(), BTreeMap::new());
        let mut page = self.log.read(&keys, None).await;
        loop {
            for event in page.events.iter().filter(|event| public.contains(event.key.id())) {
                let host = event.key.id().to_owned();
                if let Ok(Some(address)) = event.decode::<Address>() {
                    addresses.insert(host, address);
                } else if let Ok(Some(Connected::Connected)) = event.decode() {
                    missing.insert(host);
                }
            }
            missing.retain(|host| !addresses.contains_key(host));
            if shows || missing.is_empty() {
                return addresses.into_values().collect();
            }
            page = self.log.read(&keys, Some(page.position)).await;
        }
    }

    /// Returns the credential of a vendor, from a file beside `flake.nix`.
    fn token(&self, file: &str) -> Result<String> {
        Ok(String::from_utf8(key::unseal(Path::new(file), file, &self.key)?)?.trim().to_owned())
    }

    /// Prints what a deployment would change.
    pub(crate) async fn diff(&self) -> Result<()> {
        self.machines(true).await?;
        self.connect().await;
        let deployed = self.deployed().await?;
        let (hosts, Linked { declared, mut worlds, records, .. }) = self.prepare(&deployed).await?;
        for App { component, .. } in deployed.declared.apps.values() {
            if let Some(contents) = self.log.load(*component).await {
                let mut bytes = Vec::new();
                tokio::io::copy(&mut pin!(contents), &mut bytes).await?;
                worlds.extend(World::of(&bytes).map(|world| (*component, world)));
            }
        }
        let mut changes = diff::lines(&deployed.configuration.hosts, &hosts, diff::host);
        changes.extend(diff::lines(&deployed.declared.apps, &declared.apps, |app| {
            diff::app(app, &worlds)
        }));
        println!("{}", if changes.is_empty() { "no changes".into() } else { changes.join("\n") });
        self.names(&declared, &records, true).await
    }

    /// Deploys the configuration, and prints the outcome of each host. Fails if one has not switched.
    pub(crate) async fn deploy(&self) -> Result<ExitCode> {
        // r[provider.failed]
        self.machines(false).await?;
        self.connect().await;
        let deployed = self.deployed().await?;
        let commit = nix::commit(&deployed.configuration.commit).await?;
        let (mut hosts, Linked { declared, shapes, components, records, .. }) =
            self.prepare(&deployed).await?;
        self.store(&mut hosts, &components).await?;

        let number = deployed.configuration.number + 1;
        let next = Configuration { number, hosts, declared: Encoded::new(&declared), commit };
        let mut batch = Batch::after(deployed.position);
        batch.publish("", Some(&Signed::new(&next, &self.key)));
        // r[event.shape]
        for (ty, shape) in &shapes {
            batch.publish(ty, Some(shape));
        }
        let position = self.log.append(batch).await.map_err(|_| {
            anyhow!("another deployment was published in the meantime: run `locket deploy` again")
        })?;
        println!("deployment {number}");
        let follow = self.follow(position, &next, |line| println!("{line}"));
        let (succeeded, named) = future::join(follow, self.names(&declared, &records, false)).await;
        named?;
        Ok(u8::from(!succeeded).into())
    }

    async fn deployed(&self) -> Result<Deployed> {
        let types = [Key::of::<Signed<Configuration>>(""), Key::of::<Shape>("")];
        let page = self.log.read(&types, None).await;
        let (hosts, declared) = (BTreeMap::new(), Encoded::new(&Declared::default()));
        let mut configuration = Configuration { number: 0, hosts, declared, commit: String::new() };
        let mut shapes = BTreeMap::new();
        for event in &page.events {
            if let Ok(Some(signed)) = event.decode::<Signed<Configuration>>() {
                configuration = signed.verify(&self.key.public())?;
            } else if let Some(shape) = event.decode::<Shape>()? {
                shapes.insert(event.key.id().to_owned(), shape);
            }
        }
        // Another release can encode this part in another way.
        let declared = configuration.declared.decode().unwrap_or_default();
        Ok(Deployed { position: page.position, configuration, declared, shapes })
    }

    /// Evaluates, builds and links the configuration.
    async fn prepare(&self, deployed: &Deployed) -> Result<(Hosts, Linked)> {
        // Each host is evaluated by a process of its own.
        let hosts = self.declared.hosts.keys().map(nix::host);
        let (hosts, apps) = future::try_join(future::try_join_all(hosts), nix::apps()).await?;
        // A host whose system is deployed keeps it.
        let old = &deployed.configuration.hosts;
        let kept =
            |name: &HostName, path: &Path| old.get(name).filter(|it| it.path == path).cloned();
        let built = hosts.iter().filter(|(name, host)| kept(name, &host.path).is_none());
        let outputs = built.map(|(_, host)| &host.outputs);
        let outputs = outputs.chain(apps.values().map(|app| &app.outputs)).map(String::as_str);
        nix::run(["build", "--no-link"].into_iter().chain(outputs)).await?;
        let mut linked = self.link(deployed, apps)?;

        let archives = old.values().flat_map(|host| &host.archives);
        let known = archives.map(|it| (it.path.clone(), it.contents)).collect();
        let mut systems = BTreeMap::new();
        for (name, nix::Host { path, secrets, public, certificates, records, .. }) in hosts {
            linked.records.extend(records);
            let key = self.host(&name);
            if public {
                // No host has this name, as it contains a space.
                let shared = derive_key(&self.key, "public hosts").to_bytes();
                let public = core::Public { key: Encrypted::new(&shared, &key), certificates };
                linked.declared.public.insert(name.clone(), public);
            }
            let secrets = secrets.iter().map(|(secret, file)| {
                let contents = key::unseal(file, &format!("modules/{secret}.secret"), &self.key)?;
                Ok((secret.clone(), Encrypted::new(&contents, &key)))
            });
            let secrets = secrets.collect::<Result<_>>()?;
            let system = if let Some(system) = kept(&name, &path) {
                System { secrets, ..system }
            } else {
                let (archives, cached) = nix::closure(&path, &known).await?;
                let contents = |path: &_| known.get(path).copied().unwrap_or(ABSENT.into());
                let archive = |path| Archive { contents: contents(&path), path };
                let archives = archives.into_iter().map(archive).collect();
                System { id: key.public(), path, cached, archives, secrets }
            };
            systems.insert(name, system);
        }
        Ok((systems, linked))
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
            if !deployed.declared.apps.values().any(|app| app.component == component) {
                next.components.push(app.component);
            }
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
        let arguments = app.settings.iter().map(|(setting, text)| {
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
    async fn store(&self, hosts: &mut Hosts, components: &[PathBuf]) -> Result<()> {
        for path in components {
            self.log.store(&fs::read(path)?[..]).await?;
        }
        let archives = hosts.values_mut().flat_map(|host| &mut host.archives);
        let archives: Vec<_> = archives.filter(|it| it.contents == ABSENT.into()).collect();
        let paths: BTreeSet<_> = archives.iter().map(|archive| archive.path.clone()).collect();
        let store = async |path: PathBuf| {
            let mut export = nix::export(&path)?;
            let contents = export.stdout.take().context("the output is a pipe")?;
            let digest = self.log.store(contents).await?;
            ensure!(export.wait().await?.success(), "Nix can't export `{}`", path.display());
            anyhow::Ok((path, digest))
        };
        let stored = stream::iter(paths).map(store).buffer_unordered(16);
        let stored: HashMap<_, _> = stored.try_collect().await?;
        for archive in archives {
            archive.contents = stored[&archive.path];
        }
        Ok(())
    }

    /// Prints the outcome of each host, and returns whether all have switched.
    ///
    /// It does not wait for the hosts that are offline.
    async fn follow(&self, start: Position, next: &Configuration, print: impl Fn(String)) -> bool {
        let (mut after, time) = (start, Instant::now());
        let mut hosts: BTreeSet<_> = next.hosts.keys().map(HostName::to_string).collect();
        let width = hosts.iter().map(String::len).max().unwrap_or(0);
        let connected = self.log.read(&[Key::of::<Connected>("")], None).await.events;
        let is_online = |host: &String| connected.iter().any(|event| event.key.id() == host);
        for host in hosts.extract_if(.., |host| !is_online(host)) {
            print(format!("  {host:width$}  offline, switches when it connects"));
        }
        let (mut pending, mut succeeded) = (BTreeSet::new(), true);
        // A host that is pending can stay so for days.
        while !hosts.is_subset(&pending) {
            let page = self.log.read(&[Key::of::<Switched>("")], Some(after)).await;
            after = page.position;
            for event in page.events {
                let (host, seconds) = (event.key.id(), time.elapsed().as_secs());
                let Ok(Some(Switched { number, outcome })) = event.decode() else { continue };
                if number < next.number || !hosts.contains(host) {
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
                    pending.insert(host.to_owned());
                } else {
                    hosts.remove(host);
                    succeeded &= outcome == Outcome::Switched;
                }
            }
        }
        succeeded
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, path::Path};

    use locket_core::Author;
    use locket_log::{Durable, Store, storage};

    use super::*;

    /// The smallest component.
    const COMPONENT: &[u8] = b"\0asm\x0d\0\x01\0";

    async fn locket() -> Locket<Durable> {
        let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
        let declared = r#"{ "log": { "hosts": ["server"], "storage": "" }, "hosts": {} }"#;
        let declared = serde_json::from_str(declared).unwrap();
        Locket { key: SecretKey::generate(), declared, log: store.durable(Author::Locket) }
    }

    fn apps(directory: &Path, settings: &str, secrets: &str) -> BTreeMap<AppName, nix::App> {
        let component = directory.join("app.wasm");
        fs::write(&component, COMPONENT).unwrap();
        let app = format!(
            r#"{{ "blog": {{ "hosts": ["server"], "component": {component:?}, "outputs": "",
                "settings": {settings}, "secrets": {secrets} }} }}"#
        );
        serde_json::from_str(&app).unwrap()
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
    async fn a_public_host_that_is_connected_has_an_address() {
        let locket = locket().await;
        let publish = async |host, ipv4: Option<&str>| {
            let mut batch = Batch::after(locket.log.read(&[], None).await.position);
            match ipv4.map(str::to_owned) {
                None => batch.publish(host, Some(&Connected::Connected)),
                ipv4 => batch.publish(host, Some(&Address { ipv4, ipv6: None })),
            }
            locket.log.append(batch).await.unwrap();
        };
        publish("laptop", Some("203.0.113.1")).await;
        publish("server", None).await;
        let public = ["offline", "server"].map(str::to_owned).into();
        assert_eq!(locket.addresses(&public, true).await, []);
        let (addresses, ()) =
            tokio::join!(locket.addresses(&public, false), publish("server", Some("203.0.113.7")));
        assert_eq!(addresses.len(), 1);
        assert_eq!(addresses[0].ipv4.as_deref(), Some("203.0.113.7"));
    }

    #[tokio::test]
    async fn the_outcome_of_each_host_that_is_online_is_printed() {
        let locket = locket().await;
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
            let mut batch = Batch::after(locket.log.read(&[], None).await.position);
            batch.publish(host, Some(&Switched { number, outcome }));
            locket.log.append(batch).await.unwrap();
        };

        let lines = RefCell::new(Vec::new());
        let print = |line| lines.borrow_mut().push(line);
        let (succeeded, ()) = tokio::join!(locket.follow(after, &next, print), async {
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
        assert_eq!(lines.into_inner(), expected);
    }
}
