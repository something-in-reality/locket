//! What the cache keeps: the narinfo of each path a declared system reaches through references,
//! and the NAR each of those names. Everything else is removed.

use std::collections::{BTreeMap, BTreeSet};

use locket::schema::nix::StorePath;
use nix_store::Narinfo;

/// What the cache removes: narinfos by their store paths' hash parts, and NARs by file name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removal {
    /// The narinfos no system reaches.
    pub narinfos: BTreeSet<String>,
    /// The NARs no narinfo a system reaches names.
    pub nars: BTreeSet<String>,
}

/// Returns what the cache removes, given the systems a declaration states, the narinfos it holds
/// by their paths' hash parts, and the NARs it holds.
///
/// A system reaches its own path and, through each narinfo's references, every path of its
/// closure the cache holds a narinfo of.
pub fn removal<'a>(
    systems: impl IntoIterator<Item = &'a StorePath>,
    narinfos: &BTreeMap<String, Narinfo>,
    nars: &BTreeSet<String>,
) -> Removal {
    let mut reached = BTreeSet::new();
    let mut next: Vec<&str> = systems.into_iter().map(StorePath::hash_part).collect();
    while let Some(hash) = next.pop() {
        if !reached.insert(hash) {
            continue;
        }
        if let Some(narinfo) = narinfos.get(hash) {
            next.extend(narinfo.references.iter().map(StorePath::hash_part));
        }
    }
    let kept: BTreeSet<&str> = reached
        .iter()
        .filter_map(|hash| narinfos.get(*hash))
        .map(|narinfo| narinfo.nar.as_str())
        .collect();
    Removal {
        narinfos: narinfos
            .keys()
            .filter(|hash| !reached.contains(hash.as_str()))
            .cloned()
            .collect(),
        nars: nars
            .iter()
            .filter(|nar| !kept.contains(nar.as_str()))
            .cloned()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> StorePath {
        StorePath(format!(
            "/nix/store/{}-{name}",
            name.repeat(32 / name.len())
        ))
    }

    /// Returns the narinfo of `name`, whose NAR is `<nar>.nar`, referring to `references`.
    fn narinfo(name: &str, nar: &str, references: &[&str]) -> (String, Narinfo) {
        let path = path(name);
        let narinfo = Narinfo {
            path: path.clone(),
            nar: format!("{nar}.nar"),
            size: 1,
            references: references.iter().map(|name| self::path(name)).collect(),
        };
        (path.hash_part().to_owned(), narinfo)
    }

    /// `c` refers to `b` and `b` to `a`; `d` refers to `a`; `e` shares its NAR with `b`.
    fn held() -> (BTreeMap<String, Narinfo>, BTreeSet<String>) {
        let narinfos = BTreeMap::from([
            narinfo("a", "na", &[]),
            narinfo("b", "nb", &["a"]),
            narinfo("c", "nc", &["b", "c"]),
            narinfo("d", "nd", &["a"]),
            narinfo("e", "nb", &[]),
        ]);
        let nars = ["na", "nb", "nc", "nd", "orphan"].map(|nar| format!("{nar}.nar"));
        (narinfos, nars.into())
    }

    fn names(set: &BTreeSet<String>) -> Vec<&str> {
        set.iter().map(String::as_str).collect()
    }

    #[test]
    fn a_system_keeps_its_closure_and_its_nars_and_everything_else_is_removed() {
        let (narinfos, nars) = held();
        let removal = removal([&path("c")], &narinfos, &nars);
        assert_eq!(
            names(&removal.narinfos),
            [path("d").hash_part(), path("e").hash_part()]
        );
        assert_eq!(names(&removal.nars), ["nd.nar", "orphan.nar"]);
    }

    #[test]
    fn a_nar_another_reached_narinfo_names_is_kept() {
        let (narinfos, nars) = held();
        let removal = removal([&path("b"), &path("d")], &narinfos, &nars);
        assert_eq!(
            names(&removal.narinfos),
            [path("c").hash_part(), path("e").hash_part()]
        );
        assert_eq!(names(&removal.nars), ["nc.nar", "orphan.nar"]);
    }

    #[test]
    fn a_declaration_of_no_system_removes_everything() {
        let (narinfos, nars) = held();
        let removal = removal([], &narinfos, &nars);
        assert_eq!(removal.narinfos.len(), narinfos.len());
        assert_eq!(removal.nars, nars);
    }

    #[test]
    fn a_system_the_cache_lacks_keeps_nothing() {
        let (narinfos, nars) = held();
        assert_eq!(removal([&path("z")], &narinfos, &nars).nars, nars);
    }
}
