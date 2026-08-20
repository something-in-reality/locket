//! Closures: the generic system every host of a system double boots into,
//! and the host's own system it converges to. Both are the same composition —
//! a host's closure is the generic system plus what the lock says that host
//! is — and both evaluate the belmont their [`Options`] pin, so a caller
//! holding one lock's options builds one boot contract.

use anyhow::{Context, Result};
use identity::Name;
use lock::{Cluster, Lock, Nixpkgs, Spec, Topology};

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
    /// The spec is the whole of what nix reads of the declaration, the
    /// topology is where the cluster's services are, and the repo is the tree
    /// the spec's paths are relative to.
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
            &lock.spec(host)?,
            &lock.to_topology(),
            cluster.repo().to_string_lossy().as_ref(),
        )?;
        nix::realise(options, &expr)
            .await
            .with_context(|| format!("composing host `{host}`"))
    }
}

/// The generic system's closure: nix, the mesh and the daemon, with no host's
/// configuration at all. One per nix system double, identical for every host
/// of that double — which is what lets one UKI name it and one image serve
/// them all.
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
        &serde_json::json!({
            "nixpkgs": nix::nixpkgs(nixpkgs)?,
            "layout": nix::layout()?,
            "belmont": options.flake()?,
            "system": system,
        }),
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
    spec: &Spec<'_>,
    topology: &Topology,
    tree: &str,
) -> Result<String> {
    let args = expressions.document(
        "args.json",
        &serde_json::json!({
            "spec": serde_json::to_value(spec).context("rendering the spec")?,
            "topology": endpoints(topology),
            "layout": nix::layout()?,
            "belmont": options.flake()?,
            "unpinned": nix::source(),
            "tree": tree,
        }),
    )?;
    Ok(format!(
        "(import {compose} (builtins.fromJSON (builtins.readFile {args})))\
         .config.system.build.{TOPLEVEL}",
        compose = expressions.at("compose.nix").display(),
        args = args.display(),
    ))
}

/// Renders the topology as the composition's argument: endpoint ids as the
/// text [`identity::EndpointId`] renders to, which is what the daemon's
/// config parses back.
fn endpoints(topology: &Topology) -> serde_json::Value {
    let text = |ids: &[identity::EndpointId]| -> Vec<String> {
        ids.iter().map(ToString::to_string).collect()
    };
    serde_json::json!({
        "log": text(&topology.log),
        "object": text(&topology.object),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::Value;

    use super::*;

    fn nixpkgs() -> Nixpkgs {
        Nixpkgs {
            rev: "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap(),
            hash: "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
        }
    }

    /// Returns the arguments an expression was handed, read back from the
    /// document it reads them out of.
    fn args(expressions: &Expressions) -> Value {
        serde_json::from_slice(&std::fs::read(expressions.at("args.json")).unwrap()).unwrap()
    }

    /// The generic system takes the system double and the nixpkgs pin and
    /// nothing else: no host, no cluster, no tree — which is the whole of why
    /// one closure serves every host of a double.
    #[test]
    fn the_generic_expression_names_no_host() {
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
        assert_eq!(args["nixpkgs"]["rev"], nixpkgs().rev.as_str());
        assert_eq!(args["spec"], Value::Null, "{args}");
        assert_eq!(args["tree"], Value::Null, "{args}");
    }

    /// Returns a spec carrying one file, for the composition to render.
    fn spec<'a>(
        host: &'a Name,
        location: &'a lock::Location,
        pin: &'a Nixpkgs,
        src: &'a str,
    ) -> Spec<'a> {
        Spec {
            host,
            system: "x86_64-linux",
            location,
            nixpkgs: lock::spec::Fetch {
                kind: "github",
                owner: "nixos",
                repo: "nixpkgs",
                rev: &pin.rev,
                nar_hash: &pin.hash,
            },
            modules: Vec::new(),
            packages: BTreeSet::new(),
            files: vec![lock::spec::File {
                src,
                dst: "/etc/motd".into(),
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
        }
    }

    /// Every argument travels in the document, so a spec, a tree or a system
    /// double holding nix syntax is read as the data it is.
    #[test]
    fn the_arguments_travel_as_documents() {
        let expressions = Expressions::open().unwrap();
        let (host, location) = ("dev-3".parse().unwrap(), lock::Location::Metal);
        let (pin, src) = (nixpkgs(), "${weird}/''");
        let expr = compose(
            &expressions,
            &Options::default(),
            &spec(&host, &location, &pin, src),
            &Topology {
                log: Vec::new(),
                object: Vec::new(),
            },
            "/repo/${weird}",
        )
        .unwrap();
        assert!(!expr.contains("weird"), "{expr}");
        let composed = args(&expressions);
        assert_eq!(composed["spec"]["host"], "dev-3");
        assert_eq!(composed["spec"]["files"][0]["src"], src);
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

    /// The generic system evaluates the belmont its options pin, and its
    /// build knobs are the caller's: the daemon the UKI's cmdline names is
    /// built from the belmont the lock declares rather than from whatever the
    /// assembling operator's environment happens to name.
    #[test]
    fn the_generic_system_evaluates_the_belmont_its_options_pin() {
        let rev: lock::Rev = "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap();
        let options = Options::default().belmont(&rev).jobs(4).cores(2);
        let expressions = Expressions::open().unwrap();
        generic(&expressions, &options, "x86_64-linux", &nixpkgs(), TOPLEVEL).unwrap();

        let belmont = args(&expressions)["belmont"].as_str().unwrap().to_owned();
        assert_eq!(belmont.matches("rev=").count(), 1, "{belmont}");
        assert!(belmont.ends_with(&format!("rev={rev}")), "{belmont}");
        assert_eq!(belmont, options.flake().unwrap());
    }

    /// The UKI is realised from the generic system, so nothing composes a
    /// host's toplevel into one.
    #[test]
    fn the_uki_attribute_is_the_generic_systems() {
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

    /// The topology reaches nix as the text an endpoint id renders to.
    #[test]
    fn the_topology_reaches_nix_as_endpoint_ids() {
        let id = identity::SecretKey::from_bytes(&[3; 32]).public();
        let rendered = endpoints(&Topology {
            log: vec![id],
            object: Vec::new(),
        });
        assert_eq!(rendered["log"][0], id.to_string());
        assert_eq!(rendered["object"], serde_json::json!([]));
    }
}
