//! Closures: the generic system every host of a system boots into,
//! and the host's own system it converges to. Both are the same composition,
//! a host's closure being the generic system plus what the lock says that
//! host is, and both evaluate the belmont a revision holds, so one lock builds
//! one boot contract.

use belmont_nix::{FlakeRef, Options};
use identity::Name;
use lock::{Cluster, Lock, Nixpkgs, spec::Fetch};
use protocol::{Rev, StorePath};
use serde::Serialize;
use serde_json::value::RawValue;

use crate::Build;
use crate::error::Result;
use crate::nix::{self, Expressions};

/// The attribute a system's closure is realised from.
const TOPLEVEL: &str = "toplevel";

/// The NixOS category: a host declared under `[nixos.hosts]`, built into the
/// closure the lock composes for it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Nixos;

impl Build for Nixos {
    /// Composes `host` and realises its toplevel.
    ///
    /// The build input is the whole of what nix reads of the declaration, and
    /// the repo is the tree the spec's paths are relative to. The belmont the
    /// composition evaluates is the one `lock` declares, so a generation pins
    /// its own lock's belmont by construction.
    async fn build(
        &self,
        lock: &Lock,
        cluster: &Cluster,
        host: &Name,
        options: &Options,
    ) -> Result<StorePath> {
        let expressions = Expressions::open()?;
        let input = RawValue::from_string(lock.render_input(host)?)?;
        let expr = compose(&expressions, &input, &Source::new(lock, cluster)?)?;
        Ok(belmont_nix::build(&expr, options).await?)
    }
}

/// The generic system's closure: nix, the mesh and the daemon, with no host's
/// configuration at all.
///
/// One per nix system, identical for every host of that system, which is
/// what lets one UKI name it and one image serve them all.
#[derive(Debug, Clone)]
pub struct Closure {
    system: String,
    nixpkgs: Nixpkgs,
    belmont: FlakeRef,
    toplevel: StorePath,
}

impl Closure {
    /// Realises the generic closure for `system` from the belmont `rev` names,
    /// under the lock's nixpkgs pin and `options`.
    ///
    /// The generic system carries the daemon, and the UKI's cmdline names its
    /// toplevel, so the reference is held here and every other attribute of
    /// this system is realised from the same one. A `path:` source refuses,
    /// because nix echoes a claimed revision back on one having held the
    /// source to nothing.
    ///
    /// # Errors
    ///
    /// Whatever realising the generic system refuses with.
    pub async fn new(
        system: &str,
        nixpkgs: &Nixpkgs,
        rev: &Rev,
        options: &Options,
    ) -> Result<Self> {
        let belmont = nix::source().pinned(rev)?;
        let toplevel = realise(system, nixpkgs, &belmont, TOPLEVEL, options).await?;
        Ok(Closure {
            system: system.to_owned(),
            nixpkgs: nixpkgs.clone(),
            belmont,
            toplevel,
        })
    }

    /// Returns the nix system the closure is for.
    #[must_use]
    pub fn system(&self) -> &str {
        &self.system
    }

    /// Returns the closure itself.
    #[must_use]
    pub fn toplevel(&self) -> &StorePath {
        &self.toplevel
    }

    /// Realises another attribute of the same generic system.
    ///
    /// The UKI is realised through here, so its cmdline names this closure's
    /// toplevel by construction.
    pub(crate) async fn attribute(&self, attr: &str, options: &Options) -> Result<StorePath> {
        realise(&self.system, &self.nixpkgs, &self.belmont, attr, options).await
    }
}

/// Realises `attr` of the generic system for `system`.
async fn realise(
    system: &str,
    nixpkgs: &Nixpkgs,
    belmont: &FlakeRef,
    attr: &str,
    options: &Options,
) -> Result<StorePath> {
    let expressions = Expressions::open()?;
    let expr = generic(&expressions, belmont, system, nixpkgs, attr)?;
    Ok(belmont_nix::build(&expr, options).await?)
}

/// The arguments `generic.nix` reads.
#[derive(Debug, Serialize)]
struct Generic<'a> {
    /// The lock's nixpkgs pin as the node `fetchTree` resolves it through.
    nixpkgs: Fetch<'a>,
    /// The flake reference this composition evaluates belmont from, held to
    /// the revision the lock declares.
    belmont: String,
    /// The nix system the closure is for.
    system: &'a str,
}

/// The arguments `compose.nix` reads: what the host builds from, and where
/// this builder read it from.
///
/// The document is two nested objects and nothing else, which is the whole of
/// the digest audit. `input` is the declaration, rendered once by
/// [`Lock::render_input`] and nested here as those exact bytes, so what nix
/// evaluates is what [`Lock::digest`] hashed. [`Source`] is where this builder
/// found what the input names, which a build identity must not carry.
#[derive(Debug, Serialize)]
struct Composition<'a> {
    /// The host's build input, nested whole: the bytes the digest hashes.
    input: &'a RawValue,
    /// Where this builder reads the input's sources from.
    source: &'a Source,
}

/// Where a builder reads a composition's sources from.
///
/// Paths of the builder host, never of the declaration. The composition reads
/// each thing the input names below one of them and holds nothing else, so the
/// digest covers everything that enters the closure: belmont's own content by
/// the revision it hashes, the data repo's by the selection hashes, and a
/// sealed blob's by its address in the input. The paths themselves are not
/// hashed, so two builders with different checkouts derive one digest for one
/// host.
#[derive(Debug, Serialize)]
struct Source {
    /// The flake reference this composition evaluates belmont from, held to
    /// the revision the lock declares.
    belmont: String,
    /// That reference with no revision held, which a builder host is handed so
    /// the generations it builds pin their own lock's belmont.
    unpinned: String,
    /// The data repo the spec's `src` and `modules` paths are relative to.
    tree: String,
    /// The cluster's committed blobs, which the spec's addresses name below
    /// (`lock::Cluster::secrets_dir`).
    blobs: String,
}

impl Source {
    /// Returns where this builder reads `cluster`'s sources from, with the
    /// belmont held to the revision `lock` declares.
    ///
    /// The revision comes off the lock being built, so a generation cannot
    /// evaluate a belmont its own declaration does not name.
    fn new(lock: &Lock, cluster: &Cluster) -> Result<Self> {
        let unpinned = nix::source();
        Ok(Source {
            belmont: unpinned.pinned(&lock.belmont().rev)?.to_string(),
            unpinned: unpinned.to_string(),
            tree: cluster.repo().to_string_lossy().into_owned(),
            blobs: cluster.secrets_dir().to_string_lossy().into_owned(),
        })
    }
}

/// Renders the generic system's `attr` as one nix expression.
///
/// The arguments travel in `args.json` and the expression interpolates the
/// two paths alone.
fn generic(
    expressions: &Expressions,
    belmont: &FlakeRef,
    system: &str,
    nixpkgs: &Nixpkgs,
    attr: &str,
) -> Result<String> {
    let args = expressions.document(
        "args.json",
        &Generic {
            nixpkgs: nixpkgs.into(),
            belmont: belmont.to_string(),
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
/// two paths alone. `input` is [`Lock::render_input`]'s rendering, carried
/// through rather than re-rendered.
fn compose(expressions: &Expressions, input: &RawValue, source: &Source) -> Result<String> {
    let args = expressions.document("args.json", &Composition { input, source })?;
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

    use lock::{Input, Spec, Topology};
    use serde_json::Value;

    use super::*;

    // The revision every fixture pin names.
    fn rev() -> Rev {
        "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap()
    }

    // The source a local build supplies: two paths of this machine and the
    // flake reference it evaluates belmont from.
    fn source(tree: &str) -> Source {
        Source {
            belmont: belmont().to_string(),
            unpinned: nix::source().to_string(),
            tree: tree.into(),
            blobs: format!("{tree}/clusters/dev/secrets"),
        }
    }

    // The belmont a generic system evaluates, held to a revision as every
    // production build holds it.
    fn belmont() -> FlakeRef {
        FlakeRef::from("github:012-dev/belmont".to_owned())
            .pinned(&rev())
            .unwrap()
    }

    // Returns a build input rendered, which is what the composition nests.
    fn rendered(input: &Input<'_>) -> Box<RawValue> {
        RawValue::from_string(serde_json::to_string(input).unwrap()).unwrap()
    }

    fn nixpkgs() -> Nixpkgs {
        Nixpkgs {
            rev: "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap(),
            hash: "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
        }
    }

    // Returns the arguments an expression was handed, read back from the
    // document it reads them out of.
    fn args(expressions: &Expressions) -> Value {
        serde_json::from_slice(&fs_err::read(expressions.at("args.json")).unwrap()).unwrap()
    }

    // The generic system takes the system and the nixpkgs pin and nothing
    // else. That is the whole of why one closure serves every host of a
    // system.
    #[test]
    fn generic_expression_names_no_host() {
        let expressions = Expressions::open().unwrap();
        let expr = generic(
            &expressions,
            &belmont(),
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
        assert_eq!(args["source"], Value::Null, "{args}");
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
                sealed: None,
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
    // holding nix syntax is read as the data it is.
    #[test]
    fn arguments_travel_as_documents() {
        let expressions = Expressions::open().unwrap();
        let (host, location) = ("dev-3".parse().unwrap(), lock::Location::Metal);
        let (pin, src) = (nixpkgs(), "${weird}/''");
        let expr = compose(
            &expressions,
            &rendered(&input(&host, &location, &pin, src, nowhere())),
            &source("/repo/${weird}"),
        )
        .unwrap();
        assert!(!expr.contains("weird"), "{expr}");
        let composed = args(&expressions);
        assert_eq!(composed["input"]["spec"]["host"], "dev-3");
        assert_eq!(composed["input"]["spec"]["files"][0]["src"], src);
        assert_eq!(composed["source"]["tree"], "/repo/${weird}");

        let expressions = Expressions::open().unwrap();
        let expr = generic(
            &expressions,
            &belmont(),
            "x86_64-linux${weird}",
            &nixpkgs(),
            TOPLEVEL,
        )
        .unwrap();
        assert!(!expr.contains("weird"), "{expr}");
        assert_eq!(args(&expressions)["system"], "x86_64-linux${weird}");
    }

    // The daemon the UKI's cmdline names is built from the belmont a revision
    // holds, rather than from whatever the assembling operator's environment
    // happens to name.
    #[test]
    fn generic_system_evaluates_the_belmont_a_revision_holds() {
        let expressions = Expressions::open().unwrap();
        generic(
            &expressions,
            &belmont(),
            "x86_64-linux",
            &nixpkgs(),
            TOPLEVEL,
        )
        .unwrap();

        let rendered = args(&expressions)["belmont"].as_str().unwrap().to_owned();
        assert_eq!(rendered.matches("rev=").count(), 1, "{rendered}");
        assert!(rendered.ends_with(&format!("rev={}", rev())), "{rendered}");
        assert_eq!(rendered, belmont().to_string());
    }

    // The belmont a host's composition evaluates is the one its own lock
    // declares, read off that lock rather than asked of the caller.
    #[test]
    fn composition_evaluates_the_belmont_the_lock_declares() {
        let cluster = crate::fixture::cluster();
        let lock = crate::fixture::lock(&cluster);
        let source = Source::new(&lock, &cluster).unwrap();

        let declared = lock.belmont().rev;
        assert_eq!(source.belmont.matches("rev=").count(), 1, "{source:?}");
        assert!(
            source.belmont.ends_with(&format!("rev={declared}")),
            "{source:?}"
        );
        assert_eq!(source.unpinned, nix::source().to_string());
        assert_eq!(source.tree, cluster.repo().to_string_lossy());
    }

    #[test]
    fn uki_attribute_is_the_generic_systems() {
        let expressions = Expressions::open().unwrap();
        let expr = generic(&expressions, &belmont(), "x86_64-linux", &nixpkgs(), "uki").unwrap();
        assert!(expr.ends_with(".config.system.build.uki"), "{expr}");
        assert!(expr.contains("generic.nix"), "{expr}");
    }

    // The document nix evaluates is two nested values and nothing else: the
    // build input, carried as the bytes `Lock::digest` hashed, and the roots
    // this builder found what the input names below. The assertion is on the
    // values, not on the key names, so a field that lands in the wrong half
    // fails here rather than passing.
    #[test]
    fn every_argument_is_the_hashed_input_or_a_root_this_builder_supplies() {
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
        let source = source("/repo");
        compose(&expressions, &rendered(&input), &source).unwrap();

        let read: Value =
            serde_json::from_str(&fs_err::read_to_string(expressions.at("args.json")).unwrap())
                .unwrap();
        assert_eq!(
            read,
            serde_json::json!({
                "input": serde_json::to_value(&input).unwrap(),
                "source": serde_json::to_value(&source).unwrap(),
            })
        );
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
            &rendered(&input(
                &host,
                &location,
                &pin,
                "features/shell/zsh/home/.zshrc",
                Topology {
                    log: vec![id],
                    object: Vec::new(),
                },
            )),
            &source("/repo"),
        )
        .unwrap();

        let args = args(&expressions);
        assert_eq!(args["input"]["topology"]["log"][0], id.to_string());
        assert_eq!(args["input"]["topology"]["object"], serde_json::json!([]));
        assert_eq!(args["input"]["spec"]["nixpkgs"]["narHash"], pin.hash);
    }
}
