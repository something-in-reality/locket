//! `palm new` — the opinionated scaffold. A 012 application is a wasm
//! component repo: a slim flake importing palm's `flakeModules.app` (the
//! shape — toolchain, component build, checks — lives there, once), a WIT
//! world, and direnv wiring. Writing it is an effect; this module is part
//! of the impure edge.

use std::fs;
use std::process::Command;

use anyhow::{Context, Result, bail};

const FILES: &[(&str, &str)] = &[
    ("flake.nix", include_str!("../templates/flake.nix")),
    ("Cargo.toml", include_str!("../templates/Cargo.toml")),
    // The lockfile ships with the template: a scaffolded repo passes
    // `nix flake check` offline, before cargo has ever run in it.
    ("Cargo.lock", include_str!("../templates/Cargo.lock")),
    ("src/lib.rs", include_str!("../templates/lib.rs")),
    ("wit/app.wit", include_str!("../templates/app.wit")),
    (".envrc", include_str!("../templates/envrc")),
    (".gitignore", include_str!("../templates/gitignore")),
];

pub fn scaffold(name: &str) -> Result<()> {
    let valid = name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid {
        bail!("`{name}` is not a valid application name ([a-z][a-z0-9-]*)");
    }

    let dir = std::env::current_dir()?.join(name);
    if dir.exists() {
        bail!("{} already exists", dir.display());
    }

    let underscored = name.replace('-', "_");
    for (rel, template) in FILES {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let body = template
            .replace("__UNDERSCORE_NAME__", &underscored)
            .replace("__NAME__", name);
        fs::write(&path, body).with_context(|| format!("writing {}", path.display()))?;
    }

    for args in [["init", "-qb", "main"].as_slice(), ["add", "-A"].as_slice()] {
        let status = Command::new("git")
            .current_dir(&dir)
            .args(args)
            .status()
            .context("running git")?;
        if !status.success() {
            bail!("git {} exited with {status}", args.join(" "));
        }
    }

    println!("scaffolded {}", dir.display());
    println!("next: cd {name} && direnv allow && nix flake check");
    Ok(())
}
