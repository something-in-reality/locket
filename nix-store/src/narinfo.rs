//! A narinfo: one `Key: value` per line, as nix writes it to a binary cache.

use std::str::FromStr;

use locket::schema::nix::StorePath;

use crate::Error;

/// What a narinfo states of its path: the path, the NAR that holds it, and the paths it refers
/// to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Narinfo {
    /// The store path: `StorePath`.
    pub path: StorePath,
    /// The NAR's file name: `URL` without its directory `nar/`.
    pub nar: String,
    /// The NAR's size in bytes as the cache holds it: `FileSize`.
    pub size: u64,
    /// The store paths it refers to: `References`, each a name in the store.
    pub references: Vec<StorePath>,
}

/// Returns the value of each line of `text` that holds one, in order, as `(key, value)`.
fn fields(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key, value.trim()))
}

impl FromStr for Narinfo {
    type Err = Error;

    /// Parses a narinfo's `StorePath`, `URL`, `FileSize` and `References`; a narinfo without
    /// `References` refers to nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Missing`] where `StorePath`, `URL` or `FileSize` is absent, and
    /// [`Error::Invalid`] where a value does not parse.
    fn from_str(text: &str) -> Result<Narinfo, Error> {
        let field = |key: &str| fields(text).find_map(|(k, value)| (k == key).then_some(value));
        let required = |key: &'static str| field(key).ok_or(Error::Missing(key));
        let invalid = |what: &'static str, value: &str| Error::Invalid {
            what,
            value: value.to_owned(),
        };
        let path = required("StorePath")?;
        let path: StorePath = path.parse().map_err(|_| invalid("store path", path))?;
        let url = required("URL")?;
        let nar = url
            .strip_prefix("nar/")
            .filter(|file| !file.is_empty() && !file.contains('/'))
            .ok_or_else(|| invalid("nar url", url))?;
        let size = required("FileSize")?;
        let size = size.parse().map_err(|_| invalid("file size", size))?;
        let references = field("References")
            .unwrap_or_default()
            .split_whitespace()
            .map(|name| {
                let path = format!("/nix/store/{name}");
                path.parse().map_err(|_| invalid("reference", name))
            })
            .collect::<Result<_, _>>()?;
        Ok(Narinfo {
            path,
            nar: nar.to_owned(),
            size,
            references,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The narinfo nix 2.35 wrote on x86_64-linux for a path `b` that refers to a path `a`, with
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
    fn a_narinfo_names_its_path_its_nar_by_url_and_file_size_and_its_references() {
        assert_eq!(
            WRITTEN.parse::<Narinfo>().expect("a narinfo"),
            Narinfo {
                path: StorePath("/nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-b".into()),
                nar: "1fjdxxh8c0x81v01v7cagy5npk68fr5hl2iifmd35wsig41xrhiw.nar".into(),
                size: 160,
                references: vec![StorePath(
                    "/nix/store/rgvx8qcw68vk0jy581zc2ij45vd3ihbd-a".into()
                )],
            }
        );
    }

    #[test]
    fn a_narinfo_with_no_references_refers_to_nothing() {
        for references in ["References: \n", "References:\n", ""] {
            let text = WRITTEN.replace(
                "References: rgvx8qcw68vk0jy581zc2ij45vd3ihbd-a\n",
                references,
            );
            let narinfo = text.parse::<Narinfo>().expect("a narinfo");
            assert_eq!(
                narinfo.references,
                Vec::<StorePath>::new(),
                "{references:?}"
            );
        }
    }

    #[test]
    fn a_narinfo_without_a_field_it_needs_or_with_one_that_does_not_parse_is_refused() {
        let without = |key: &str| {
            let lines = WRITTEN.lines().filter(|line| !line.starts_with(key));
            lines.collect::<Vec<_>>().join("\n").parse::<Narinfo>()
        };
        assert!(matches!(
            without("StorePath"),
            Err(Error::Missing("StorePath"))
        ));
        assert!(matches!(without("URL"), Err(Error::Missing("URL"))));
        assert!(matches!(
            without("FileSize"),
            Err(Error::Missing("FileSize"))
        ));
        let replaced = |from: &str, to: &str| WRITTEN.replace(from, to).parse::<Narinfo>();
        for (from, to) in [
            ("/nix/store/jwq8", "/gnu/store/jwq8"),
            ("URL: nar/", "URL: other/"),
            ("FileSize: 160", "FileSize: many"),
            ("References: rgvx8", "References: a/b rgvx8"),
        ] {
            assert!(
                matches!(replaced(from, to), Err(Error::Invalid { .. })),
                "{to}"
            );
        }
    }
}
