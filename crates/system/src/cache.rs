//! [`Cache`]: a binary cache in a directory of the host, written file by file, from which nix
//! adds store objects with `nix copy --from file://<directory>`. A host adds what it fetches from
//! its builder this way ([`store::fetch`](crate::store::fetch)), and a builder what the operator
//! copies to it.
//!
//! A cache holds `nix-cache-info`, which names the store it is of; `<hash part>.narinfo` for each
//! store object; and each object's NAR, uncompressed, at the location its narinfo's `URL` names,
//! `nar/<NAR hash>.nar`. nix checks each NAR against its narinfo's hash and size, and each
//! narinfo's signature against the keys it is told to trust ([`Trust`]).

use locket::filesystem::{create, directory, failed, write};
use locket::schema::nix::narinfo::{CacheKey, NarInfo};
use locket::schema::nix::{STORE, StorePath};
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, ErrorCode, OpenFlags, PathFlags,
};
use wasip3::wit_stream;
use wit_bindgen::{StreamReader, StreamResult};

use crate::log::{nix, output};
use crate::{Error, Result};

/// The directory of the caches, which a component granted `unsafe` writes; the host's module
/// creates it.
pub const CACHES: &str = "/var/cache/locket/nix";

/// The file that tells nix that a directory is a binary cache, and of which store.
const INFO: &str = "nix-cache-info";

/// The number of bytes requested by each read of a stream of NARs.
const READ: u64 = 64 * 1024;

/// Whose signature nix requires on each store object it adds from a cache.
#[derive(Debug, Clone, Copy)]
pub enum Trust<'a> {
    /// A signature by one of these keys, on each object that is not content-addressed.
    Keys(&'a [CacheKey]),
    /// None: the operator copied the objects, and the store takes them as `nix-store --import`
    /// would.
    Operator,
}

/// A binary cache in a directory of [`CACHES`], which [`Cache::remove`] removes.
#[derive(Debug)]
pub struct Cache {
    name: String,
}

impl Cache {
    /// Creates the cache `name` in [`CACHES`], empty: a cache of that name left by an earlier
    /// round is removed first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] if the component is not granted `unsafe`, or a file of the cache
    /// cannot be removed or written.
    pub async fn create(name: &str) -> Result<Cache> {
        let caches = directory(CACHES).await?;
        removed(&caches, name, &format!("{CACHES}/{name}")).await?;
        let info = format!("StoreDir: {STORE}\n");
        write(CACHES, &format!("{name}/{INFO}"), info.as_bytes()).await?;
        Ok(Cache {
            name: name.to_owned(),
        })
    }

    /// Adds `narinfo` and its NAR, whose bytes `nar` streams, to the cache. The narinfo's URL
    /// must be that of its NAR uncompressed ([`NarInfo::file`]).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] for a narinfo of another URL, and [`Error::Locket`] if a file
    /// cannot be written.
    pub async fn add(&self, narinfo: &NarInfo, nar: StreamReader<u8>) -> Result<()> {
        let file = self.file(narinfo)?;
        let written = create(&self.directory(), &file).await?;
        let done = written.write_via_stream(nar, 0).await;
        done.map_err(|code| failed(&format!("write `{}/{file}`", self.directory()), code))?;
        self.narinfo(narinfo).await
    }

    /// Adds `narinfo` and its NAR to the cache: the next `NarSize` bytes of `nars`. The
    /// narinfo's URL must be that of its NAR uncompressed ([`NarInfo::file`]).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] for a narinfo of another URL or a stream that ends before the
    /// NAR does, and [`Error::Locket`] if a file cannot be written.
    pub async fn take(&self, narinfo: &NarInfo, nars: &mut StreamReader<u8>) -> Result<()> {
        let file = self.file(narinfo)?;
        let unwritten = |code| failed(&format!("write `{}/{file}`", self.directory()), code);
        let written = create(&self.directory(), &file).await?;
        let (mut writer, reader) = wit_stream::new::<u8>();
        let done = written.write_via_stream(reader, 0);
        let fed = async move {
            let mut left = narinfo.nar_size;
            while left > 0 {
                let want = usize::try_from(left.min(READ)).unwrap_or(usize::MAX);
                let (result, chunk) = nars.read(Vec::with_capacity(want)).await;
                let read = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
                left = left.saturating_sub(read);
                let ended = matches!(result, StreamResult::Dropped | StreamResult::Cancelled);
                if !writer.write_all(chunk).await.is_empty() || (ended && left > 0) {
                    return false;
                }
            }
            true
        };
        let (whole, done) = futures::join!(fed, async { done.await });
        done.map_err(unwritten)?;
        if !whole {
            return Err(Error::Invalid {
                what: "NARs",
                value: format!("a stream that ends within the NAR of `{}`", narinfo.path),
            });
        }
        self.narinfo(narinfo).await
    }

    /// Adds `paths`, and the objects they refer to, from the cache to the host's store with
    /// `nix copy`, which requires `trust` of each.
    ///
    /// # Errors
    ///
    /// Returns the error of `nix copy`, which is [`Error::Exited`] if an object is not in the
    /// cache or its store, its NAR does not match its narinfo, or it lacks a signature that
    /// `trust` requires.
    pub async fn copy(&self, paths: &[StorePath], trust: Trust<'_>) -> Result<()> {
        output(nix(copy(&self.url(), paths, trust))).await?;
        Ok(())
    }

    /// Removes the cache and every file in it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] if a file cannot be removed.
    pub async fn remove(self) -> Result<()> {
        let caches = directory(CACHES).await?;
        removed(&caches, &self.name, &self.directory()).await
    }

    /// Returns the directory of the cache.
    fn directory(&self) -> String {
        format!("{CACHES}/{}", self.name)
    }

    /// Returns the URL of the cache: `file://` and its directory.
    fn url(&self) -> String {
        format!("file://{}", self.directory())
    }

    /// Returns the path in the cache of the NAR of `narinfo`, its URL, which must be that of
    /// its NAR uncompressed ([`NarInfo::file`]).
    fn file(&self, narinfo: &NarInfo) -> Result<String> {
        let expected = NarInfo::file(&narinfo.nar_hash);
        if narinfo.url != expected {
            return Err(Error::Invalid {
                what: "URL of an uncompressed NAR",
                value: narinfo.url.clone(),
            });
        }
        Ok(expected)
    }

    /// Writes `narinfo` to the cache.
    async fn narinfo(&self, narinfo: &NarInfo) -> Result<()> {
        let content = narinfo.to_string();
        Ok(write(&self.directory(), &narinfo.name(), content.as_bytes()).await?)
    }
}

/// Returns the `nix` arguments that copy `paths` from the cache at `url`, requiring `trust`.
fn copy(url: &str, paths: &[StorePath], trust: Trust<'_>) -> Vec<String> {
    let mut words = ["copy", "--from", url].map(str::to_owned).to_vec();
    match trust {
        Trust::Keys(keys) => {
            let keys: Vec<String> = keys.iter().map(ToString::to_string).collect();
            words.extend(["--option".to_owned(), "trusted-public-keys".to_owned()]);
            words.push(keys.join(" "));
        }
        Trust::Operator => words.push("--no-check-sigs".to_owned()),
    }
    words.extend(paths.iter().map(ToString::to_string));
    words
}

/// Removes the directory `name` in `parent`, which is at `at`, with each file in it and in its
/// directories. A missing directory is not an error.
async fn removed(parent: &Descriptor, name: &str, at: &str) -> Result<()> {
    let flags = DescriptorFlags::READ | DescriptorFlags::MUTATE_DIRECTORY;
    let directory = (parent.open_at(
        PathFlags::empty(),
        name.to_owned(),
        OpenFlags::DIRECTORY,
        flags,
    ))
    .await;
    let directory = match directory {
        Ok(directory) => directory,
        Err(ErrorCode::NoEntry) => return Ok(()),
        Err(code) => return Err(failed(&format!("open `{at}`"), code).into()),
    };
    let (listed, end) = directory.read_directory();
    let listed = listed.collect().await;
    end.await
        .map_err(|code| failed(&format!("read `{at}`"), code))?;
    for entry in listed {
        let path = format!("{at}/{}", entry.name);
        if matches!(entry.type_, DescriptorType::Directory) {
            Box::pin(removed(&directory, &entry.name, &path)).await?;
        } else {
            (directory.unlink_file_at(entry.name.clone()))
                .await
                .map_err(|code| failed(&format!("remove `{path}`"), code))?;
        }
    }
    (parent.remove_directory_at(name.to_owned()))
        .await
        .map_err(|code| failed(&format!("remove `{at}`"), code).into())
}

#[cfg(test)]
mod tests {
    use locket::schema::test::path;

    use super::*;

    #[test]
    fn a_copy_trusts_the_builders_keys_or_takes_the_operators_objects_unsigned() {
        let key = CacheKey::of("test-guest".to_owned(), &[1; 32]);
        let paths = [path("system")];
        let url = "file:///var/cache/locket/nix/fetch";
        let keys = std::slice::from_ref(&key);
        let trusted = copy(url, &paths, Trust::Keys(keys));
        let signed = ["copy", "--from", url, "--option", "trusted-public-keys"];
        let expected = [signed.map(str::to_owned).to_vec(), vec![key.to_string()]].concat();
        assert_eq!(trusted, [expected, vec![paths[0].to_string()]].concat());
        let operator = copy(url, &paths, Trust::Operator);
        let unsigned = ["copy", "--from", url, "--no-check-sigs", paths[0].as_str()];
        assert_eq!(operator, unsigned);
    }
}
