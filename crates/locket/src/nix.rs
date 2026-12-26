//! The processes of Nix and Git.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context, Result, bail, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use locket_core::{AppName, Digest, HostName};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::process::{Child, Command};

use crate::providers::{cloudflare::Cloudflare, google_cloud::GoogleCloud};

/// The configuration, as `flake.nix` declares it.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Configuration {
    pub(crate) log: Log,
    pub(crate) hosts: BTreeMap<HostName, serde_json::Value>,
    pub(crate) google_cloud: Option<GoogleCloud>,
    pub(crate) cloudflare: Option<Cloudflare>,
}

#[derive(Deserialize)]
pub(crate) struct Log {
    pub(crate) hosts: Vec<HostName>,
    pub(crate) storage: String,
}

/// A host as Nix describes it. Each secret is the store path of an encrypted file.
#[derive(Deserialize)]
pub(crate) struct Host {
    pub(crate) path: PathBuf,
    pub(crate) secrets: BTreeMap<String, PathBuf>,
    pub(crate) public: bool,
    /// The names for which its modules use a certificate.
    pub(crate) certificates: BTreeSet<String>,
    /// The records of its modules.
    pub(crate) records: Vec<serde_json::Value>,
    pub(crate) outputs: String,
}

/// An app as Nix describes it.
#[derive(Deserialize)]
pub(crate) struct App {
    pub(crate) hosts: BTreeSet<HostName>,
    pub(crate) component: PathBuf,
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) secrets: BTreeMap<String, PathBuf>,
    pub(crate) outputs: String,
}

/// Decodes a file that describes a host or an app, and adds what builds all that it names.
const DESCRIPTION: &str = "file: with builtins;
    fromJSON (unsafeDiscardStringContext file.text) // { outputs = \"${file.drvPath}^*\"; }";

/// Evaluates the configuration in this directory.
pub(crate) async fn configuration() -> Result<Configuration> {
    ensure!(Path::new("flake.nix").exists(), "there is no `flake.nix` in this directory");
    evaluate(&[".#locket"]).await
}

/// Evaluates the description of a host.
pub(crate) async fn host(name: &HostName) -> Result<(HostName, Host)> {
    Ok((name.clone(), evaluate(&[&format!(".#hosts.{name}"), "--apply", DESCRIPTION]).await?))
}

/// Evaluates the descriptions of the apps.
pub(crate) async fn apps() -> Result<BTreeMap<AppName, App>> {
    let apply = format!("builtins.mapAttrs (_: {DESCRIPTION})");
    evaluate(&[".#apps", "--apply", &apply]).await
}

async fn evaluate<T: DeserializeOwned>(arguments: &[&str]) -> Result<T> {
    let json = output(Command::new("nix").args(["eval", "--json"]).args(arguments)).await?;
    Ok(serde_json::from_str(&json)?)
}

/// Runs a command of Nix, which prints its progress and its errors.
pub(crate) async fn run(arguments: impl IntoIterator<Item = &str>) -> Result<()> {
    let status = Command::new("nix").args(arguments).status().await.context("`nix`")?;
    ensure!(status.success(), "Nix has failed");
    Ok(())
}

/// Returns the paths of a system that no public cache contains, each after those that it
/// references, and the paths of the cache that these reference. `known` is not in the cache.
pub(crate) async fn closure(
    system: &Path,
    known: &HashMap<PathBuf, Digest>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let store = async |options: &str, paths: &[PathBuf]| {
        let mut command = Command::new("nix-store");
        let paths = output(command.args(options.split(' ')).args(paths)).await?;
        anyhow::Ok(paths.lines().map(PathBuf::from).collect::<Vec<_>>())
    };
    let all = store("--query --requisites", &[system.to_owned()]).await?;
    let unknown: Vec<_> = all.iter().filter(|path| !known.contains_key(*path)).cloned().collect();
    let check = "--store https://cache.nixos.org --check-validity --print-invalid";
    let absent = stream::iter(unknown.chunks(32)).map(|paths| store(check, paths));
    let absent: HashSet<_> = absent.buffer_unordered(16).try_concat().await?.into_iter().collect();
    let is_archived = |path: &PathBuf| known.contains_key(path) || absent.contains(path);
    let archives: Vec<_> = all.into_iter().filter(is_archived).collect();
    if archives.is_empty() {
        return Ok((archives, vec![system.to_owned()]));
    }
    let cached = store("--query --references", &archives).await?.into_iter();
    let cached: BTreeSet<_> = cached.filter(|path| !is_archived(path)).collect();
    Ok((archives, cached.into_iter().collect()))
}

/// Starts a process that writes the archive of a store path.
pub(crate) fn export(path: &Path) -> Result<Child> {
    Ok(Command::new("nix-store").arg("--export").arg(path).stdout(Stdio::piped()).spawn()?)
}

/// Returns the current commit, which contains all changes and succeeds the deployed commit.
// r[deploy.successor]
pub(crate) async fn commit(deployed: &str) -> Result<String> {
    let changes = git(&["status", "--porcelain", "--untracked-files=no"]).await?;
    ensure!(changes.is_empty(), "there are changes without a commit: commit them");
    let is_successor = git(&["merge-base", "--is-ancestor", deployed, "HEAD"]).await.is_ok();
    ensure!(
        is_successor || deployed.is_empty(),
        "this branch does not contain the deployed commit {deployed}: pull or merge it"
    );
    Ok(git(&["rev-parse", "HEAD"]).await?.trim().to_owned())
}

/// Runs a command of Git, and returns its output.
pub(crate) async fn git(arguments: &[&str]) -> Result<String> {
    output(Command::new("git").args(arguments)).await
}

/// Returns the first seven characters of a commit or a digest.
pub(crate) fn short(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}

/// Returns the standard output of a process.
///
/// Its error is the last message of Nix or Git, without the trace before it.
async fn output(command: &mut Command) -> Result<String> {
    let output = command.stdin(Stdio::null()).output().await.context("`nix` or `git`")?;
    if !output.status.success() {
        bail!("{}", message(&String::from_utf8_lossy(&output.stderr)));
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn message(stderr: &str) -> &str {
    let start = ["error:", "fatal:"].iter().filter_map(|it| Some(stderr.rfind(it)? + it.len()));
    stderr[start.max().unwrap_or(0)..].trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_has_no_trace() {
        let trace = "error:\n       … while calling the 'throw' builtin\n         at /nix/store/x:1:2:\n\n       \
                     error: app `blog`: there is no host `web`: add `hosts.web`\n";
        assert_eq!(message(trace), "app `blog`: there is no host `web`: add `hosts.web`");
        let trace = "error:\n       … while evaluating the option `x':\n\n       error:\n       \
                     Failed assertions:\n       - set `y`\n";
        assert_eq!(message(trace), "Failed assertions:\n       - set `y`");
        assert_eq!(message("fatal: not a git repository\n"), "not a git repository");
        assert_eq!(message("something else\n"), "something else");
    }
}
