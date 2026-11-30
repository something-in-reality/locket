//! [`LockFile`]: a flake's `flake.lock`, read for the inputs each of its inputs declares.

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
/// the path of inputs from the root it follows.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Node {
    #[serde(default)]
    inputs: BTreeMap<String, serde_json::Value>,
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
}
