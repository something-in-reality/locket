//! The feature tree read into modules and file placements.

use std::path::Path;

use anyhow::{Result, bail};

use crate::lock::manifest::{FeaturePath, Subpath};
use crate::lock::{File, User};

use super::tree::{nix_modules, rel, subpath, tree_of, walk};

pub(super) fn enumerate_modules(
    root: &Path,
    features: &[FeaturePath],
) -> Result<(Vec<Subpath>, Vec<User>)> {
    let mut modules = Vec::new();
    let mut users = Vec::new();
    for f in features {
        let dir = root.join("features").join(f.as_str());
        let user_module = match f.as_str().strip_prefix("users/") {
            Some(user) => {
                let default_nix = dir.join("default.nix");
                if !default_nix.is_file() {
                    bail!("feature `{f}` declares no user (missing default.nix)");
                }
                users.push(User {
                    name: user.to_string(),
                    module: subpath(root, &default_nix)?,
                    uid: Some(derived_uid(user)),
                });
                Some(default_nix)
            }
            None => None,
        };
        for p in nix_modules(&dir)? {
            if user_module.as_deref() == Some(p.as_path()) {
                continue;
            }
            modules.push(subpath(root, &p)?);
        }
    }
    for (i, a) in users.iter().enumerate() {
        for b in &users[i + 1..] {
            if a.uid == b.uid && a.name != b.name {
                bail!(
                    "uid collision: `{}` and `{}` both derive {} — rename one",
                    a.name,
                    b.name,
                    a.uid.unwrap_or_default()
                );
            }
        }
    }
    Ok((modules, users))
}

/// A uid purely in the name: sha256 folded into 3000..29999 — above the
/// system and first-human ranges, below the dynamic ones. Seed-independent by
/// design: a name is the same account everywhere, and rotation moves no
/// files. Collisions refuse at resolve, so the range holds one name each.
fn derived_uid(name: &str) -> u32 {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(format!("012/uid/{name}"));
    3000 + (u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 27000)
}

pub(super) fn place_files(
    root: &Path,
    features: &[FeaturePath],
    users: &[User],
) -> Result<Vec<File>> {
    let humans: Vec<String> = users
        .iter()
        .map(|u| u.name.clone())
        .filter(|n| n != "root")
        .collect();
    let mut out = Vec::new();
    for f in features {
        let unit = root.join("features").join(f.as_str());
        for p in walk(&unit)? {
            if p.extension().is_some_and(|x| x == "secret") {
                continue;
            }
            match tree_of(&unit, &p) {
                Some(("home", sub)) => {
                    let targets = match f.as_str().strip_prefix("users/") {
                        Some(user) => vec![user.to_string()],
                        None => humans.clone(),
                    };
                    for u in &targets {
                        out.push(placed_home(u, rel(root, &p)?, &sub));
                    }
                }
                Some(("root", sub)) => out.push(placed_root(rel(root, &p)?, &sub)),
                _ => {}
            }
        }
    }
    Ok(out)
}

pub fn placed_home(user: &str, src: String, sub: &str) -> File {
    let base = format!("/home/{user}");
    File {
        src,
        dst: format!("{base}/{sub}"),
        owner: user.to_string(),
        group: "users".to_string(),
        dirs: rel_ancestors(sub)
            .into_iter()
            .map(|d| format!("{base}/{d}"))
            .collect(),
    }
}

pub fn placed_root(src: String, sub: &str) -> File {
    File {
        src,
        dst: format!("/{sub}"),
        owner: "root".to_string(),
        group: "root".to_string(),
        dirs: rel_ancestors(sub)
            .into_iter()
            .skip(1) // the top-level dir (/etc, /run, …) pre-exists
            .map(|d| format!("/{d}"))
            .collect(),
    }
}

fn rel_ancestors(rel: &str) -> Vec<String> {
    let parts: Vec<&str> = rel.split('/').collect();
    let mut acc = String::new();
    let mut out = Vec::new();
    for part in &parts[..parts.len().saturating_sub(1)] {
        if acc.is_empty() {
            acc = part.to_string();
        } else {
            acc = format!("{acc}/{part}");
        }
        out.push(acc.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::derived_uid;

    #[test]
    fn uids_are_pure_in_the_name() {
        assert_eq!(derived_uid("dyl"), derived_uid("dyl"));
        assert_ne!(derived_uid("dyl"), derived_uid("root"));
    }

    #[test]
    fn uids_land_between_system_and_dynamic_ranges() {
        for name in ["dyl", "root", "alice", "bob", "postgres"] {
            let uid = derived_uid(name);
            assert!((3000..30000).contains(&uid), "{name} derived {uid}");
        }
    }
}
