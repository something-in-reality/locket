//! Reading declarations from the `providers` directory of a declaration: a TOML file into its
//! type, and a directory of them by name.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::de::DeserializeOwned;

use crate::{Error, Result};

/// Returns the declaration in the TOML file at `path`.
pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    toml::from_str(&fs_err::read_to_string(path)?).map_err(|source| Error::Parse {
        path: path.to_owned(),
        source,
    })
}

/// Returns the declarations in the directory at `path`, each `<name>.toml` by its name. An absent
/// directory declares none.
pub(crate) fn read_directory<T: DeserializeOwned>(path: &Path) -> Result<BTreeMap<String, T>> {
    let entries = match fs_err::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    entries
        .map(|entry| {
            let file = entry?.path();
            let name = file
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(".toml"))
                .ok_or_else(|| Error::Entry {
                    path: file.clone(),
                    expected: "a file named `<name>.toml`",
                })?;
            Ok((name.to_owned(), read(&file)?))
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use serde::Deserialize;
    use tempfile::TempDir;

    use super::{read, read_directory};
    use crate::Error;

    /// Returns a directory holding each file of `files`, by its path below the directory.
    pub(crate) fn directory(files: &[(&str, &str)]) -> TempDir {
        let directory = tempfile::tempdir().unwrap();
        for (path, contents) in files {
            let path = directory.path().join(path);
            fs_err::create_dir_all(path.parent().unwrap()).unwrap();
            fs_err::write(path, contents).unwrap();
        }
        directory
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Value {
        value: u32,
    }

    #[test]
    fn a_file_reads_into_its_type() {
        let root = directory(&[("a/b.toml", "value = 1")]);
        assert_eq!(
            read::<Value>(&root.path().join("a/b.toml")).unwrap(),
            Value { value: 1 }
        );
    }

    #[test]
    fn a_missing_file_is_refused_with_its_path() {
        let root = directory(&[]);
        let path = root.path().join("b.toml");
        let error = read::<Value>(&path).unwrap_err();
        assert!(matches!(&error, Error::Read(_)));
        assert!(
            error.to_string().contains(&*path.to_string_lossy()),
            "{error}"
        );
    }

    #[test]
    fn a_file_that_does_not_parse_names_its_path() {
        let root = directory(&[("b.toml", "value = \"one\"")]);
        let path = root.path().join("b.toml");
        assert!(matches!(
            read::<Value>(&path),
            Err(Error::Parse { path: refused, .. }) if refused == path
        ));
    }

    #[test]
    fn a_directory_reads_each_file_by_its_name() {
        let root = directory(&[
            ("zones/a.dev.toml", "value = 1"),
            ("zones/b.dev.toml", "value = 2"),
        ]);
        assert_eq!(
            read_directory::<Value>(&root.path().join("zones")).unwrap(),
            BTreeMap::from([
                ("a.dev".to_owned(), Value { value: 1 }),
                ("b.dev".to_owned(), Value { value: 2 }),
            ])
        );
        assert!(
            read_directory::<Value>(&root.path().join("absent"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_directory_entry_without_the_toml_extension_is_refused() {
        let root = directory(&[("zones/README", "")]);
        assert!(matches!(
            read_directory::<Value>(&root.path().join("zones")),
            Err(Error::Entry { path, .. }) if path.ends_with("zones/README")
        ));
    }
}
