//! [`LockFile`]: a flake's `flake.lock`, read for the inputs each of its inputs declares and the
//! revision each input is locked to.

use std::collections::BTreeMap;

use serde::Deserialize;

/// A flake's `flake.lock`, as nix writes it: a graph of nodes from the root node, each naming its
/// inputs.
///
/// Deserialize reads the file's JSON.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LockFile {
    nodes: BTreeMap<String, Node>,
    root: String,
}

/// A node of the lock: the inputs its flake declares, each the key of the node it locks to or
/// the path of inputs from the root it follows, and the source it is locked to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Node {
    #[serde(default)]
    inputs: BTreeMap<String, serde_json::Value>,
    locked: Option<Locked>,
}

/// The source a node is locked to: its revision, when its source has one, and its NAR hash.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Locked {
    rev: Option<String>,
    #[serde(rename = "narHash")]
    nar_hash: Option<String>,
}

impl LockFile {
    /// Returns the names of the inputs the flake's input `input` declares, those it follows
    /// among them, or `None` when the lock holds no input `input`.
    #[must_use]
    pub fn inputs<'a>(&'a self, input: &str) -> Option<impl Iterator<Item = &'a str> + use<'a>> {
        let root = self.nodes.get(&self.root)?;
        let node = root.inputs.get(input)?.as_str()?;
        let node = self.nodes.get(node)?;
        Some(node.inputs.keys().map(String::as_str))
    }

    /// Returns each input of the root that locks a node of its own, by name, with the revision
    /// it is locked to: its source's revision, else its NAR hash.
    #[must_use]
    pub fn revisions(&self) -> BTreeMap<&str, &str> {
        let Some(root) = self.nodes.get(&self.root) else {
            return BTreeMap::new();
        };
        root.inputs
            .iter()
            .filter_map(|(input, node)| {
                let locked = self.nodes.get(node.as_str()?)?.locked.as_ref()?;
                let revision = locked.rev.as_deref().or(locked.nar_hash.as_deref())?;
                Some((input.as_str(), revision))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // An input's declared inputs are its node's, followed or locked; a non-flake input declares
    // none, and an input the lock lacks is `None`.
    #[test]
    fn inputs_are_those_the_inputs_node_declares() {
        let lock: LockFile = serde_json::from_str(
            r#"{
              "nodes": {
                "alt": { "inputs": { "nixpkgs": ["nixpkgs"], "systems": "systems" }, "locked": {} },
                "nixpkgs": { "locked": {} },
                "systems": { "locked": {} },
                "root": { "inputs": { "alt": "alt", "nixpkgs": "nixpkgs" } }
              },
              "root": "root",
              "version": 7
            }"#,
        )
        .expect("a lock file");
        let inputs = |input| lock.inputs(input).map(Iterator::collect::<Vec<_>>);
        assert_eq!(inputs("alt"), Some(vec!["nixpkgs", "systems"]));
        assert_eq!(inputs("nixpkgs"), Some(vec![]));
        assert_eq!(inputs("belmont"), None);
    }

    // An input's revision is its locked source's revision, else its NAR hash; an input that
    // follows another locks no node of its own.
    #[test]
    fn revisions_are_each_root_inputs_locked_revision() {
        let lock: LockFile = serde_json::from_str(
            r#"{
              "nodes": {
                "nixpkgs": { "locked": { "rev": "e713fda", "narHash": "sha256-A=" } },
                "belmont": { "locked": { "narHash": "sha256-B=" } },
                "root": { "inputs": { "nixpkgs": "nixpkgs", "belmont": "belmont", "other": ["nixpkgs"] } }
              },
              "root": "root",
              "version": 7
            }"#,
        )
        .expect("a lock file");
        assert_eq!(
            lock.revisions(),
            BTreeMap::from([("belmont", "sha256-B="), ("nixpkgs", "e713fda")])
        );
    }
}
