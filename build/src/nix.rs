//! The nix edge: the expressions build ships, materialised where nix reads
//! them, and the one call that realises an attribute. Nix's stdout carries
//! the store paths it printed and nothing else is read from it; a failure
//! rides out as nix's own words.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use lock::{Nixpkgs, Rev, spec::Fetch};
use proc::{Item, Stream};
use protocol::Layout;
use serde_json::Value;
use tokio::sync::mpsc::Sender;

use crate::Artifact;

/// The expressions, embedded in the binary. They import one another by
/// relative path, so an invocation writes them out together.
const EXPRESSIONS: [(&str, &str); 5] = [
    ("boot.nix", include_str!("../nix/boot.nix")),
    ("compose.nix", include_str!("../nix/compose.nix")),
    ("generic.nix", include_str!("../nix/generic.nix")),
    ("pool.nix", include_str!("../nix/pool.nix")),
    ("route.nix", include_str!("../nix/route.nix")),
];

/// The expressions on disk, for the length of one invocation.
pub(crate) struct Expressions(tempfile::TempDir);

impl Expressions {
    /// Write the embedded expressions out.
    pub(crate) fn open() -> Result<Self> {
        let dir = tempfile::tempdir().context("a directory for the nix expressions")?;
        for (name, source) in EXPRESSIONS {
            std::fs::write(dir.path().join(name), source)
                .with_context(|| format!("writing the expression {name}"))?;
        }
        Ok(Expressions(dir))
    }

    /// The path an expression is imported by.
    pub(crate) fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// Write `args` beside the expressions and answer the path they read it
    /// from. Every argument travels in this one document rather than as
    /// interpolated text, so nothing an argument holds can be read as nix
    /// syntax.
    pub(crate) fn document(&self, name: &str, args: &Value) -> Result<PathBuf> {
        let path = self.at(name);
        let json = serde_json::to_vec(args).context("rendering the arguments")?;
        std::fs::write(&path, json).with_context(|| format!("writing the argument {name}"))?;
        Ok(path)
    }
}

/// How a build runs: the knobs nix takes, where it links what it realises,
/// which belmont the composition evaluates, and where the words go. The
/// default is the local build every caller but the builder makes — nix's own
/// settings, no link, the ambient belmont, and the words read only by the
/// refusal that carries them.
#[derive(Debug, Default)]
pub struct Options {
    jobs: Option<u32>,
    cores: Option<u32>,
    root: Option<PathBuf>,
    belmont: Option<Rev>,
    items: Option<Sender<Item>>,
}

impl Options {
    /// Run at most `jobs` derivations at once — nix's `--max-jobs`. Unset,
    /// nix's own setting decides.
    pub fn jobs(mut self, jobs: u32) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// Give each derivation `cores` cores — nix's `--cores`, where 0 is the
    /// machine. Unset, nix's own setting decides.
    pub fn cores(mut self, cores: u32) -> Self {
        self.cores = Some(cores);
        self
    }

    /// Link what nix realises at `link`, so nix's own collector cannot take
    /// it. Unset, the build links nothing and roots nothing.
    pub fn root(mut self, link: impl Into<PathBuf>) -> Self {
        self.root = Some(link.into());
        self
    }

    /// Evaluate the composition from the belmont `rev` names — the revision
    /// a cluster's lock pins, which is what makes a cluster's declared
    /// belmont the one that builds it. Unset, the ambient reference answers
    /// whatever it names.
    pub fn belmont(mut self, rev: &Rev) -> Self {
        self.belmont = Some(rev.clone());
        self
    }

    /// Send every item the run produces to `items` as it arrives.
    pub fn items(mut self, items: Sender<Item>) -> Self {
        self.items = Some(items);
        self
    }

    /// The flake reference the composition evaluates belmont from, held to
    /// the revision [`Options::belmont`] names.
    pub fn flake(&self) -> Result<String> {
        match &self.belmont {
            Some(rev) => pinned(&source(), rev),
            None => Ok(source()),
        }
    }

    /// The same reference with no revision held — what a builder host is
    /// handed, so the generation it builds pins the belmont its own lock
    /// declares rather than the one that built its daemon.
    pub(crate) fn source(&self) -> String {
        source()
    }
}

/// The belmont a composition evaluates from — the one spelling of the
/// reference in the workspace. `BELMONT_FLAKE` is the flake ref this binary
/// was built with: a release build pins it at compile time and a builder host
/// carries it in the daemon's environment. Absent, the workspace answers as a
/// git flake, so a development build composes from the tree it was compiled
/// in and the source filter is git's.
fn source() -> String {
    match option_env!("BELMONT_FLAKE")
        .map(str::to_owned)
        .or_else(|| std::env::var("BELMONT_FLAKE").ok())
    {
        // A bare path is a flake ref under the `path:` scheme; anything else
        // is already one.
        Some(flake) if flake.starts_with('/') => format!("path:{flake}"),
        Some(flake) => flake,
        None => {
            let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .expect("the build crate sits in the workspace root");
            format!("git+file://{}", workspace.display())
        }
    }
}

/// `source` held to one revision through nix's own `rev` flake-ref parameter,
/// replacing whatever revision the reference already carries: nix reads the
/// first `rev` and drops the rest, so a second would leave the incoming one
/// in force.
///
/// A `path:` source refuses. nix accepts `rev` on a path flake and echoes the
/// claimed revision back having verified it against nothing, so the pin would
/// name a revision without holding the source to it.
fn pinned(source: &str, rev: &Rev) -> Result<String> {
    if source.starts_with("path:") {
        bail!(
            "`{source}` is a path flake, which carries no revision to hold it to; a pinned \
             belmont is fetched from a repository — set BELMONT_FLAKE to a git flake reference \
             such as `git+file:///srv/belmont` or `github:012-dev/belmont`, then re-run"
        );
    }
    let (base, query) = source.split_once('?').unwrap_or((source, ""));
    let mut params: Vec<String> = query
        .split('&')
        .filter(|param| !param.is_empty() && !param.starts_with("rev="))
        .map(str::to_owned)
        .collect();
    params.push(format!("rev={rev}"));
    Ok(format!("{base}?{}", params.join("&")))
}

/// The declared disk layout as the expressions read it. protocol owns the one
/// copy, and both the pool the system mounts and the disk assembly writes are
/// shaped by it.
pub(crate) fn layout() -> Result<Value> {
    serde_json::to_value(Layout::declared()).context("rendering the layout")
}

/// The lock's nixpkgs pin as the `fetchTree` node nix resolves it through —
/// the same node the spec renders, so the generic system and a host's system
/// fetch one nixpkgs.
pub(crate) fn nixpkgs(pin: &Nixpkgs) -> Result<Value> {
    serde_json::to_value(Fetch {
        kind: "github",
        owner: "nixos",
        repo: "nixpkgs",
        rev: &pin.rev,
        nar_hash: &pin.hash,
    })
    .context("rendering the nixpkgs pin")
}

/// Realise `expr` under `options` and answer the artifact nix printed.
/// `--impure` because the expression reads the data repo and the belmont
/// flake by path; the run is streamed, so every line nix writes reaches
/// [`Options::items`] while the build is still going.
pub(crate) async fn realise(options: &Options, expr: &str) -> Result<Artifact> {
    let mut command = proc::Command::new("nix");
    command.args(["build", "--print-out-paths", "--impure"]);
    match &options.root {
        Some(link) => command.arg("--out-link").arg(link),
        None => command.arg("--no-link"),
    };
    if let Some(jobs) = options.jobs {
        command.args(["--max-jobs", &jobs.to_string()]);
    }
    if let Some(cores) = options.cores {
        command.args(["--cores", &cores.to_string()]);
    }
    command.arg("--expr").arg(expr);

    let mut run = command.stream()?;
    let mut printed = Vec::new();
    let mut words = Vec::new();
    let mut exit = None;
    while let Some(item) = run.next().await {
        let item = item?;
        match &item {
            Item::Line {
                stream: Stream::Stdout,
                text,
            } => printed.push(text.clone()),
            // A sink is where a run's words live once it has one, so the
            // refusal collects them only where there is none: each line has
            // exactly one home.
            Item::Line {
                stream: Stream::Stderr,
                text,
            } if options.items.is_none() => words.push(text.clone()),
            Item::Line { .. } => {}
            Item::Exit(status) => exit = Some(*status),
        }
        if let Some(items) = &options.items {
            items.send(item).await.ok();
        }
    }

    match exit {
        Some(status) if status.success() => (),
        // proc's own refusal: the command line it ran and the whole of what
        // the run wrote, in the one spelling every subprocess fails under.
        Some(status) => {
            return Err(proc::Error::Exit {
                command: run.command().to_owned(),
                status,
                stderr: words.join("\n").into_bytes(),
            }
            .into());
        }
        None => bail!("expected an exit status from `nix build`, found none"),
    }
    match printed.as_slice() {
        [path] => Ok(Artifact::realised(PathBuf::from(path))),
        paths => bail!(
            "nix realised {} paths for one attribute; a build answers with exactly one — check \
             the belmont revision the lock pins",
            paths.len()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every expression the composition imports is carried in the binary, and
    /// a materialised set is the set they import one another by.
    #[test]
    fn the_expressions_travel_in_the_binary() {
        let expressions = Expressions::open().unwrap();
        for (name, source) in EXPRESSIONS {
            assert_eq!(
                std::fs::read_to_string(expressions.at(name)).unwrap(),
                source
            );
        }
        assert!(expressions.at("compose.nix").is_file());
    }

    /// The layout nix reads is protocol's declared one, in repart's own key
    /// spellings — the pool module matches its partitions by `Label`.
    #[test]
    fn the_layout_reaches_nix_as_repart_sections() {
        let rendered = layout().unwrap();
        assert_eq!(rendered["partitions"]["10-esp"]["Label"], "esp");
        assert_eq!(rendered["partitions"]["20-pool"]["Format"], "ext4");
    }

    /// The pin reaches nix as a fetchTree node, which verifies the hash
    /// against what it fetches.
    #[test]
    fn the_nixpkgs_pin_reaches_nix_as_a_fetch_node() {
        let pin = Nixpkgs {
            rev: "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap(),
            hash: "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
        };
        let node = nixpkgs(&pin).unwrap();
        assert_eq!(node["type"], "github");
        assert_eq!(node["owner"], "nixos");
        assert_eq!(node["repo"], "nixpkgs");
        assert_eq!(node["rev"], pin.rev.as_str());
        assert_eq!(node["narHash"], pin.hash);
    }

    /// A flake ref reaches nix as one: a store path takes the scheme it
    /// means, and a development build names the workspace it was compiled in.
    /// Unpinned, the source is what a builder host is handed.
    #[test]
    fn the_belmont_source_is_a_flake_ref() {
        let options = Options::default();
        let flake = options.flake().unwrap();
        assert!(
            flake.starts_with("path:/") || flake.starts_with("git+file://") || flake.contains(':'),
            "{flake}"
        );
        assert_eq!(flake, options.source());
    }

    /// A pinned reference names one revision and it is the lock's, whichever
    /// way the source is spelled: the parameter is nix's own, and a reference
    /// already carrying a revision has it replaced. nix reads the first `rev`
    /// and drops the rest, so a second would leave the incoming one in force.
    #[test]
    fn a_pinned_belmont_names_one_revision_and_it_is_the_locks() {
        let rev: Rev = "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap();
        let stale = "1".repeat(40);
        for source in [
            "github:012-dev/belmont".to_owned(),
            "git+https://example.invalid/belmont?ref=main".to_owned(),
            format!("github:012-dev/belmont?rev={stale}"),
            format!("git+https://example.invalid/belmont?rev={stale}&ref=main"),
        ] {
            let held = pinned(&source, &rev).unwrap();
            assert_eq!(held.matches("rev=").count(), 1, "{held}");
            assert!(held.ends_with(&format!("rev={rev}")), "{held}");
            assert!(!held.contains(&stale), "{held}");
        }
        assert_eq!(
            pinned("git+https://example.invalid/belmont?ref=main", &rev).unwrap(),
            format!("git+https://example.invalid/belmont?ref=main&rev={rev}")
        );
    }

    /// A path flake refuses to be pinned, by name and with the fix: nix
    /// echoes a claimed revision back on one without holding the source to
    /// it, and a pin that names a revision it does not hold is worse than
    /// none.
    #[test]
    fn a_path_source_refuses_to_be_pinned() {
        let rev: Rev = "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap();
        let err = pinned("path:/nix/store/aaaa-source", &rev)
            .unwrap_err()
            .to_string();
        assert!(err.contains("path flake"), "{err}");
        assert!(err.contains("BELMONT_FLAKE"), "{err}");
    }
}
