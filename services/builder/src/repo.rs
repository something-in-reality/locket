//! The data repo's fetch edge: a declared git url and a revision become a
//! store path, through nix's own fetcher — so every build acts on a pushed
//! rev's tree, never a working tree.
//!
//! A private repo's credential is nix's own `access-tokens`: the cluster
//! seals it as a `.secret`, activation lands it on the builder host before
//! this daemon starts, and nix.conf includes it. That keeps the mechanism the
//! fetcher's rather than this module's — a public repo declares nothing and
//! the fetch is anonymous.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// Fetch `rev` of the repo at `url` to the store. The url is the declared
/// remote — `[cluster] repo` on the daemon, the checkout's own remote under
/// palm — and github is the one transport, as it is for palm's push.
pub fn fetch(url: &str, rev: &str) -> Result<PathBuf> {
    let flake = format!("github:{}", github_slug(url)?);
    let out = Command::new("nix")
        .args(["flake", "prefetch", "--json"])
        .arg(format!("{flake}?rev={rev}"))
        .stderr(Stdio::inherit())
        .output()
        .context("running nix flake prefetch")?;
    if !out.status.success() {
        bail!("nix flake prefetch exited with {}", out.status);
    }
    let json: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("parsing nix flake prefetch output")?;
    let path = json["storePath"]
        .as_str()
        .context("nix flake prefetch reported no storePath")?;
    Ok(PathBuf::from(path))
}

/// The rev's short form for the product line.
pub fn short(rev: &str) -> &str {
    rev.get(..7).unwrap_or(rev)
}

/// The `OWNER/REPO` slug of a github remote url, either transport.
pub fn github_slug(url: &str) -> Result<&str> {
    let slug = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .with_context(|| {
            format!(
                "{url} is not a github remote; github is the one transport — set \
                 `[cluster] repo` to a github url and re-run palm apply"
            )
        })?;
    Ok(slug.strip_suffix(".git").unwrap_or(slug))
}

#[cfg(test)]
mod tests {
    use super::github_slug;

    #[test]
    fn the_slug_drops_transport_and_suffix() {
        for url in [
            "git@github.com:012-dev/infra.git",
            "https://github.com/012-dev/infra",
            "https://github.com/012-dev/infra.git",
        ] {
            assert_eq!(github_slug(url).unwrap(), "012-dev/infra");
        }
        assert!(github_slug("https://gitlab.com/012-dev/infra.git").is_err());
    }
}
