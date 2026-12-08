//! A narinfo: one `Key: value` per line, as nix writes it to a binary cache.

use std::num::ParseIntError;
use std::str::FromStr;

/// What `nix-cache` reads from a narinfo: the key of its event, and the object it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Narinfo {
    /// The hash part of `StorePath`: the `<digest>` of `/nix/store/<digest>-<name>`.
    pub hash: String,
    /// The NAR's file name: `URL` without its directory `nar/`.
    pub nar: String,
    /// The NAR's size in bytes as the cache holds it: `FileSize`.
    pub size: u64,
}

/// Why a narinfo does not parse.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    /// A field it needs is absent.
    #[error("narinfo lacks `{0}`")]
    Missing(&'static str),
    /// `StorePath` is not a path of `/nix/store`.
    #[error("invalid store path `{0}`")]
    StorePath(String),
    /// `URL` names no file under `nar/`.
    #[error("invalid nar url `{0}`")]
    Url(String),
    /// `FileSize` is not a number.
    #[error("invalid file size")]
    Size(#[source] ParseIntError),
}

impl Narinfo {
    /// Returns the value of each line of `text` in order, as `(key, value)`.
    pub fn fields(text: &str) -> impl Iterator<Item = (&str, &str)> {
        text.lines().filter_map(|line| line.split_once(": "))
    }
}

impl FromStr for Narinfo {
    type Err = Error;

    /// Parses a narinfo's `StorePath`, `URL` and `FileSize`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Missing`] where one of the three is absent, and the variant of the field
    /// where its value does not parse.
    fn from_str(text: &str) -> Result<Narinfo, Error> {
        let field = |key: &'static str| {
            Narinfo::fields(text)
                .find_map(|(k, value)| (k == key).then_some(value))
                .ok_or(Error::Missing(key))
        };
        let path = field("StorePath")?;
        let hash = path
            .strip_prefix("/nix/store/")
            .and_then(|name| name.split_once('-'))
            .map(|(hash, _)| hash)
            .filter(|hash| !hash.is_empty() && !hash.contains('/'))
            .ok_or_else(|| Error::StorePath(path.into()))?;
        let url = field("URL")?;
        let nar = url
            .strip_prefix("nar/")
            .filter(|file| !file.is_empty() && !file.contains('/'))
            .ok_or_else(|| Error::Url(url.into()))?;
        let size = field("FileSize")?.parse().map_err(Error::Size)?;
        Ok(Narinfo {
            hash: hash.into(),
            nar: nar.into(),
            size,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The narinfo nix 2.35 wrote on x86_64-linux for the test's path `b` with
    /// `nix copy --to 'http://…?compression=none'`.
    const WRITTEN: &str = "\
StorePath: /nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-b
URL: nar/1fjdxxh8c0x81v01v7cagy5npk68fr5hl2iifmd35wsig41xrhiw.nar
Compression: none
FileHash: sha256:1fjdxxh8c0x81v01v7cagy5npk68fr5hl2iifmd35wsig41xrhiw
FileSize: 160
NarHash: sha256:1fjdxxh8c0x81v01v7cagy5npk68fr5hl2iifmd35wsig41xrhiw
NarSize: 160
References: rgvx8qcw68vk0jy581zc2ij45vd3ihbd-a
Deriver: f29gzw946973303qhxmblni5lrc8s3pr-b.drv
";

    #[test]
    fn a_narinfo_is_keyed_by_its_store_paths_hash_and_names_its_nar_by_url_and_file_size() {
        assert_eq!(WRITTEN.len(), 402, "the size nix put");
        assert_eq!(
            WRITTEN.parse(),
            Ok(Narinfo {
                hash: "jwq8navmnqrj8mpiy15cyrswz6h0v854".into(),
                nar: "1fjdxxh8c0x81v01v7cagy5npk68fr5hl2iifmd35wsig41xrhiw.nar".into(),
                size: 160,
            })
        );
    }

    #[test]
    fn a_narinfo_without_a_field_it_needs_or_with_one_that_does_not_parse_is_refused() {
        let without = |key: &str| {
            WRITTEN
                .lines()
                .filter(|line| !line.starts_with(key))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(
            without("StorePath").parse::<Narinfo>(),
            Err(Error::Missing("StorePath"))
        );
        assert_eq!(
            without("URL").parse::<Narinfo>(),
            Err(Error::Missing("URL"))
        );
        assert_eq!(
            without("FileSize").parse::<Narinfo>(),
            Err(Error::Missing("FileSize"))
        );
        let replaced = |from: &str, to: &str| WRITTEN.replace(from, to).parse::<Narinfo>();
        assert!(matches!(
            replaced("/nix/store/jwq8", "/gnu/store/jwq8"),
            Err(Error::StorePath(_))
        ));
        assert!(matches!(
            replaced("URL: nar/", "URL: other/"),
            Err(Error::Url(_))
        ));
        assert!(matches!(
            replaced("FileSize: 160", "FileSize: many"),
            Err(Error::Size(_))
        ));
    }
}
