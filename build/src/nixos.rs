//! Closures: the generic system every host of a system double boots into,
//! and the host's own system it converges to. Both are the same composition,
//! a host's closure being the generic system plus what the lock says that
//! host is, and both evaluate the belmont their [`Options`] pin, so a caller
//! holding one lock's options builds one boot contract.

use anyhow::{Context, Result};
use identity::Name;
use lock::{Cluster, Input, Lock, Nixpkgs, spec::Fetch};
use serde::Serialize;

use crate::nix::{self, Expressions, Options};
use crate::{Artifact, Build};

/// The attribute a system's closure is realised from.
const TOPLEVEL: &str = "toplevel";

/// The NixOS register: a host declared under `[nixos.hosts]`, built into the
/// closure the lock composes for it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Nixos;

impl Build for Nixos {
    /// Composes `host` and realises its toplevel.
    ///
    /// The build input is the whole of what nix reads of the declaration, and
    /// the repo is the tree the spec's paths are relative to.
    async fn build(
        &self,
        lock: &Lock,
        cluster: &Cluster,
        host: &Name,
        options: &Options,
    ) -> Result<Artifact> {
        let expressions = Expressions::open()?;
        let expr = compose(
            &expressions,
            options,
            &lock.input(host)?,
            cluster.repo().to_string_lossy().as_ref(),
        )?;
        nix::realise(options, &expr)
            .await
            .with_context(|| format!("composing host `{host}`"))
    }
}

/// The generic system's closure: nix, the mesh and the daemon, with no host's
/// configuration at all.
///
/// One per nix system double, identical for every host of that double, which is
/// what lets one UKI name it and one image serve them all.
#[derive(Debug, Clone)]
pub struct Closure {
    system: String,
    nixpkgs: Nixpkgs,
    artifact: Artifact,
}

impl Closure {
    /// Realises the generic closure for `system` under the lock's nixpkgs
    /// pin and `options`.
    ///
    /// The generic system carries the daemon, and the UKI's cmdline names its
    /// toplevel, so `options` is where the lock's belmont pin and its declared
    /// `jobs`/`cores` reach it. [`Options::belmont`] refuses a `path:` source,
    /// so a development build refuses rather than pinning a revision it does
    /// not hold.
    pub async fn new(system: &str, nixpkgs: &Nixpkgs, options: &Options) -> Result<Self> {
        let artifact = Self::realise(system, nixpkgs, TOPLEVEL, options).await?;
        Ok(Closure {
            system: system.to_owned(),
            nixpkgs: nixpkgs.clone(),
            artifact,
        })
    }

    /// Returns the nix system double the closure is for.
    pub fn system(&self) -> &str {
        &self.system
    }

    /// Returns the closure itself.
    pub fn artifact(&self) -> &Artifact {
        &self.artifact
    }

    /// Realises another attribute of the same generic system.
    ///
    /// The UKI is realised through here, so its cmdline names this closure's
    /// toplevel by construction.
    pub(crate) async fn attribute(&self, attr: &str, options: &Options) -> Result<Artifact> {
        Self::realise(&self.system, &self.nixpkgs, attr, options).await
    }

    async fn realise(
        system: &str,
        nixpkgs: &Nixpkgs,
        attr: &str,
        options: &Options,
    ) -> Result<Artifact> {
        let expressions = Expressions::open()?;
        let expr = generic(&expressions, options, system, nixpkgs, attr)?;
        nix::realise(options, &expr)
            .await
            .with_context(|| format!("the generic {attr} for {system}"))
    }
}

/// The arguments `generic.nix` reads.
#[derive(Debug, Serialize)]
struct Generic<'a> {
    /// The lock's nixpkgs pin as the node `fetchTree` resolves it through.
    nixpkgs: Fetch<'a>,
    /// The flake reference this composition evaluates belmont from, held to
    /// the revision the lock declares.
    belmont: String,
    /// The nix system double the closure is for.
    system: &'a str,
}

/// The arguments `compose.nix` reads: what the host builds from, and where
/// this builder read it from.
///
/// Every field sits in one half or the other, which is the whole of the digest
/// audit. [`Input`] is the declaration, whose rendering [`Lock::digest`] hashes
/// and this document nests verbatim, so a field added there enters every host's
/// build identity. [`Source`] is where this builder found what the input names,
/// which a build identity must not carry.
#[derive(Debug, Serialize)]
struct Composition<'a> {
    /// The host's build input, nested whole: the bytes the digest hashes.
    input: &'a Input<'a>,
    /// Where this builder reads the input's sources from.
    #[serde(flatten)]
    source: Source<'a>,
}

/// Where a builder reads a composition's sources from.
///
/// Paths of the builder host, never of the declaration. The digest holds what
/// they point at — belmont's own content by the revision it hashes, the data
/// repo's by the selection hashes — and never the paths, so two builders with
/// different checkouts derive one digest for one host.
#[derive(Debug, Serialize)]
struct Source<'a> {
    /// The flake reference this composition evaluates belmont from, held to
    /// the revision the lock declares.
    belmont: String,
    /// That reference with no revision held, which a builder host is handed so
    /// the generations it builds pin their own lock's belmont.
    unpinned: String,
    /// The data repo the spec's paths are relative to.
    tree: &'a str,
}

/// Renders the generic system's `attr` as one nix expression.
///
/// The arguments travel in `args.json` and the expression interpolates the
/// two paths alone.
fn generic(
    expressions: &Expressions,
    options: &Options,
    system: &str,
    nixpkgs: &Nixpkgs,
    attr: &str,
) -> Result<String> {
    let args = expressions.document(
        "args.json",
        &Generic {
            nixpkgs: nixpkgs.into(),
            belmont: options.flake()?,
            system,
        },
    )?;
    Ok(format!(
        "(import {generic} (builtins.fromJSON (builtins.readFile {args})))\
         .config.system.build.{attr}",
        generic = expressions.at("generic.nix").display(),
        args = args.display(),
    ))
}

/// Renders one host's toplevel as one nix expression.
///
/// The arguments travel in `args.json` and the expression interpolates the
/// two paths alone.
fn compose(
    expressions: &Expressions,
    options: &Options,
    input: &Input<'_>,
    tree: &str,
) -> Result<String> {
    let args = expressions.document(
        "args.json",
        &Composition {
            input,
            source: Source {
                belmont: options.flake()?,
                unpinned: nix::source(),
                tree,
            },
        },
    )?;
    Ok(format!(
        "(import {compose} (builtins.fromJSON (builtins.readFile {args})))\
         .config.system.build.{TOPLEVEL}",
        compose = expressions.at("compose.nix").display(),
        args = args.display(),
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use lock::{Spec, Topology};
    use serde_json::Value;

    use super::*;

    fn nixpkgs() -> Nixpkgs {
        Nixpkgs {
            rev: "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap(),
            hash: "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
        }
    }

    // Returns the arguments an expression was handed, read back from the
    // document it reads them out of.
    fn args(expressions: &Expressions) -> Value {
        serde_json::from_slice(&std::fs::read(expressions.at("args.json")).unwrap()).unwrap()
    }

    // The generic system takes the system double and the nixpkgs pin and
    // nothing else. That is the whole of why one closure serves every host of a
    // double.
    #[test]
    fn generic_expression_names_no_host() {
        let expressions = Expressions::open().unwrap();
        let expr = generic(
            &expressions,
            &Options::default(),
            "aarch64-linux",
            &nixpkgs(),
            TOPLEVEL,
        )
        .unwrap();
        assert!(expr.contains("generic.nix"), "{expr}");
        assert!(expr.ends_with(".config.system.build.toplevel"), "{expr}");

        let args = args(&expressions);
        assert_eq!(args["system"], "aarch64-linux");
        assert_eq!(args["nixpkgs"]["rev"], nixpkgs().rev.to_string());
        assert_eq!(args["input"], Value::Null, "{args}");
        assert_eq!(args["tree"], Value::Null, "{args}");
    }

    // Returns a build input carrying one placed file and `topology`, for the
    // composition to render.
    fn input<'a>(
        host: &'a Name,
        location: &'a lock::Location,
        pin: &'a Nixpkgs,
        src: &'a str,
        topology: Topology,
    ) -> Input<'a> {
        let spec = Spec {
            host,
            system: "x86_64-linux",
            location,
            nixpkgs: pin.into(),
            modules: Vec::new(),
            packages: BTreeSet::new(),
            files: vec![lock::spec::File {
                src,
                path: "/etc/motd".into(),
                owner: "root",
                group: "root",
                dirs: Vec::new(),
                secret: false,
            }],
            persist: Vec::new(),
            services: lock::spec::Services {
                log: false,
                object: None,
                builder: None,
            },
        };
        Input { spec, topology }
    }

    // Returns the empty topology, which is what a cluster running no service
    // composes with.
    fn nowhere() -> Topology {
        Topology {
            log: Vec::new(),
            object: Vec::new(),
        }
    }

    // Every argument travels in the document, so a spec, a tree or a system
    // double holding nix syntax is read as the data it is.
    #[test]
    fn arguments_travel_as_documents() {
        let expressions = Expressions::open().unwrap();
        let (host, location) = ("dev-3".parse().unwrap(), lock::Location::Metal);
        let (pin, src) = (nixpkgs(), "${weird}/''");
        let expr = compose(
            &expressions,
            &Options::default(),
            &input(&host, &location, &pin, src, nowhere()),
            "/repo/${weird}",
        )
        .unwrap();
        assert!(!expr.contains("weird"), "{expr}");
        let composed = args(&expressions);
        assert_eq!(composed["input"]["spec"]["host"], "dev-3");
        assert_eq!(composed["input"]["spec"]["files"][0]["src"], src);
        assert_eq!(composed["tree"], "/repo/${weird}");

        let expressions = Expressions::open().unwrap();
        let expr = generic(
            &expressions,
            &Options::default(),
            "x86_64-linux${weird}",
            &nixpkgs(),
            TOPLEVEL,
        )
        .unwrap();
        assert!(!expr.contains("weird"), "{expr}");
        assert_eq!(args(&expressions)["system"], "x86_64-linux${weird}");
    }

    // The daemon the UKI's cmdline names is built from the belmont the lock
    // declares, rather than from whatever the assembling operator's environment
    // happens to name.
    #[test]
    fn generic_system_evaluates_the_belmont_its_options_pin() {
        let rev: lock::Rev = "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap();
        let options = Options::default().belmont(&rev).jobs(4).cores(2);
        let expressions = Expressions::open().unwrap();
        generic(&expressions, &options, "x86_64-linux", &nixpkgs(), TOPLEVEL).unwrap();

        let belmont = args(&expressions)["belmont"].as_str().unwrap().to_owned();
        assert_eq!(belmont.matches("rev=").count(), 1, "{belmont}");
        assert!(belmont.ends_with(&format!("rev={rev}")), "{belmont}");
        assert_eq!(belmont, options.flake().unwrap());
    }

    #[test]
    fn uki_attribute_is_the_generic_systems() {
        let expressions = Expressions::open().unwrap();
        let expr = generic(
            &expressions,
            &Options::default(),
            "x86_64-linux",
            &nixpkgs(),
            "uki",
        )
        .unwrap();
        assert!(expr.ends_with(".config.system.build.uki"), "{expr}");
        assert!(expr.contains("generic.nix"), "{expr}");
    }

    // The document nix evaluates is two halves and nothing else: the build
    // input, nested verbatim so the bytes `Lock::digest` hashes are the bytes
    // nix evaluates, and the paths this builder found the input's sources at.
    // A field added to the composition lands in one half or the other, and
    // fails here until it does.
    #[test]
    fn every_argument_is_the_hashed_input_or_a_path_this_builder_supplies() {
        let expressions = Expressions::open().unwrap();
        let (host, location) = ("dev-3".parse().unwrap(), lock::Location::Metal);
        let pin = nixpkgs();
        let input = input(
            &host,
            &location,
            &pin,
            "features/shell/zsh/home/.zshrc",
            nowhere(),
        );
        compose(&expressions, &Options::default(), &input, "/repo").unwrap();

        let document = std::fs::read_to_string(expressions.at("args.json")).unwrap();
        let hashed = serde_json::to_string(&input).unwrap();
        assert!(document.contains(&hashed), "{document}");

        let read: Value = serde_json::from_str(&document).unwrap();
        let keys: Vec<&str> = read
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["belmont", "input", "tree", "unpinned"], "{document}");
    }

    // The composition's arguments are one document with one type, so a
    // topology reaches nix as the endpoint ids the daemon's option parses
    // back and a pin as the node fetchTree resolves.
    #[test]
    fn composition_document_is_what_the_expression_reads() {
        let id = identity::SecretKey::from_bytes(&[3; 32]).public();
        let expressions = Expressions::open().unwrap();
        let (host, location) = ("dev-3".parse().unwrap(), lock::Location::Metal);
        let pin = nixpkgs();
        compose(
            &expressions,
            &Options::default(),
            &input(
                &host,
                &location,
                &pin,
                "features/shell/zsh/home/.zshrc",
                Topology {
                    log: vec![id],
                    object: Vec::new(),
                },
            ),
            "/repo",
        )
        .unwrap();

        let args = args(&expressions);
        assert_eq!(args["input"]["topology"]["log"][0], id.to_string());
        assert_eq!(args["input"]["topology"]["object"], serde_json::json!([]));
        assert_eq!(args["input"]["spec"]["nixpkgs"]["narHash"], pin.hash);
    }
}
