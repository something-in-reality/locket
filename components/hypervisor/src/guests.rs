//! Access to the Mac's guests for a single request, through the guests' directory granted by
//! `wasi:filesystem`.

use std::future::Future;
use std::pin::Pin;

use locket::filesystem::failed;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::machine::Machine;
use locket::schema::{Error, Result};
use provider::disk::Stamp;
use provider::image::Image;
use provider::{Held, Kind};
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, DirectoryEntry, ErrorCode, OpenFlags, PathFlags,
};
use wasip3::wit_bindgen::StreamReader;

use crate::guest::{self, DISK, Found, OWNER, PART};

/// The Mac, for a single request: its guests' directory and that directory's path, and the
/// locket's id.
#[derive(Debug)]
pub(crate) struct Mac {
    guests: Descriptor,
    path: String,
    locket: Id<Locket>,
}

impl Mac {
    /// Returns the guests in the directory granted at `guests`, for the locket `locket`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] if the directory is not granted.
    pub(crate) fn new(guests: String, locket: Id<Locket>) -> Result<Mac> {
        Ok(Mac {
            guests: locket::filesystem::directory(&guests)?,
            path: guests,
            locket,
        })
    }

    /// Returns the files of each guest as read, for each host that has a file or directory in the
    /// guests' directory.
    async fn found(&self) -> Result<Vec<Found>> {
        let mut hosts: Vec<String> = (entries(&self.guests, "the guests").await?)
            .into_iter()
            .filter_map(|entry| {
                let directory = matches!(entry.type_, DescriptorType::Directory);
                guest::host_of(&entry.name, directory)
            })
            .collect();
        hosts.sort();
        hosts.dedup();
        let mut found = Vec::with_capacity(hosts.len());
        for host in hosts {
            let file = read(&self.guests, &guest::file_name(&host)).await?;
            let owner = read(&self.guests, &format!("{host}/{OWNER}")).await?;
            let disk = exists(&self.guests, &format!("{host}/{DISK}")).await?;
            found.push(Found {
                host,
                file: file.map(|file| String::from_utf8_lossy(&file).into_owned()),
                owner: owner.map(|owner| String::from_utf8_lossy(&owner).into_owned()),
                disk,
            });
        }
        Ok(found)
    }

    /// Returns each guest, with whether the locket created it.
    async fn held(&self) -> Result<Vec<Held<Machine>>> {
        Ok(guest::held(&self.found().await?, &self.locket))
    }

    /// Returns the host of each guest the locket created.
    pub(crate) async fn hosts(&self) -> Result<Vec<String>> {
        let held = self.held().await?.into_iter();
        Ok(held
            .filter(|held| held.owned)
            .map(|held| held.thing.host)
            .collect())
    }

    /// Replaces `machine`'s guest file, and returns the guest as configured by the new file.
    async fn place(&self, machine: &Machine) -> Result<Machine> {
        let file = guest::file(machine, &self.path)?;
        let name = guest::file_name(&machine.host);
        self.replace(&name, file.as_bytes().to_vec()).await?;
        Ok(guest::machine(machine.host.clone(), guest::settings(&file)))
    }

    /// Creates the guest `machine` from `image`: first its directory, containing the locket's
    /// owner text; then its file; then its disk, which is the decompressed image with its
    /// credential on its ESP ([`Stamp`]). The disk is written next to its final path and renamed
    /// once complete, so the hypervisor never boots a partial disk. Returns the guest as it then
    /// exists on the Mac.
    async fn make(&self, machine: &Machine, image: StreamReader<u8>) -> Result<Machine> {
        let host = &machine.host;
        let mut image = Image::new(image).await?;
        match self.guests.create_directory_at(host.clone()).await {
            Ok(()) | Err(ErrorCode::Exist) => {}
            Err(code) => return Err(failed(&format!("make guest `{host}`"), code)),
        }
        let owner = provider::owner(&self.locket).into_bytes();
        self.replace(&format!("{host}/{OWNER}"), owner).await?;
        let made = self.place(machine).await?;
        let (part, disk) = (format!("{host}/{DISK}{PART}"), format!("{host}/{DISK}"));
        let file = create(&self.guests, &part).await?;
        let stamping = |error: std::io::Error| {
            Error::Reject(format!("failed to write credential for `{host}`: {error}"))
        };
        let mut stamp = Stamp::new(&machine.credential);
        while let Some(bytes) = image.next().await? {
            for (at, run) in stamp.take(bytes).map_err(stamping)? {
                if run.iter().any(|&byte| byte != 0) {
                    write(&file, at, run).await?;
                }
            }
        }
        stamp.finish().map_err(stamping)?;
        let writing = |code| failed(&format!("write the disk of guest `{host}`"), code);
        file.set_size(image.size()).await.map_err(writing)?;
        file.sync_data().await.map_err(writing)?;
        drop(file);
        let renamed = self.guests.rename_at(part, &self.guests, disk).await;
        renamed.map_err(writing)?;
        Ok(made)
    }

    /// Deletes the guest `host`: its file, then its directory and everything in it.
    async fn delete(&self, host: &str) -> Result<()> {
        let name = guest::file_name(host);
        match self.guests.unlink_file_at(name.clone()).await {
            Ok(()) | Err(ErrorCode::NoEntry) => {}
            Err(code) => return Err(failed(&format!("delete `{name}`"), code)),
        }
        if exists(&self.guests, host).await? {
            remove(&self.guests, host.to_owned()).await?;
        }
        Ok(())
    }

    /// Writes `bytes` to the file `path`, through a temporary file next to it that is renamed
    /// once complete.
    async fn replace(&self, path: &str, bytes: Vec<u8>) -> Result<()> {
        let part = format!("{path}{PART}");
        let file = create(&self.guests, &part).await?;
        write(&file, 0, bytes).await?;
        let writing = |code| failed(&format!("write `{path}`"), code);
        file.sync_data().await.map_err(writing)?;
        drop(file);
        let renamed = self
            .guests
            .rename_at(part, &self.guests, path.to_owned())
            .await;
        renamed.map_err(writing)
    }
}

/// The Mac's guests. Each is created from the image in its request, changed by rewriting its file,
/// recreated if its platform changes, and deleted along with its directory.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Guests;

impl Kind for Guests {
    type Account = Mac;
    type Resource = Machine;
    type Content = StreamReader<u8>;

    fn resource(machine: &Machine) -> Resource {
        guest::resource(machine)
    }

    fn replaces(from: &Machine, to: &Machine) -> bool {
        from.platform != to.platform
    }

    async fn list(mac: &Mac, stated: &[Machine]) -> Result<Vec<Held<Machine>>> {
        for machine in stated {
            guest::file(machine, &mac.path)?;
        }
        mac.held().await
    }

    async fn create(mac: &Mac, machine: &Machine, image: StreamReader<u8>) -> Result<Machine> {
        mac.make(machine, image).await
    }

    async fn update(mac: &Mac, _: &Machine, to: &Machine) -> Result<Machine> {
        mac.place(to).await
    }

    async fn delete(mac: &Mac, machine: &Machine) -> Result<()> {
        mac.delete(&machine.host).await
    }
}

/// Opens `path` in `directory` for writing, creating it or truncating it to empty.
async fn create(directory: &Descriptor, path: &str) -> Result<Descriptor> {
    let opened = directory
        .open_at(
            PathFlags::empty(),
            path.to_owned(),
            OpenFlags::CREATE | OpenFlags::TRUNCATE,
            DescriptorFlags::WRITE,
        )
        .await;
    opened.map_err(|code| failed(&format!("open `{path}`"), code))
}

/// Returns the entries of `directory`; `what` describes the directory in errors.
async fn entries(directory: &Descriptor, what: &str) -> Result<Vec<DirectoryEntry>> {
    let (entries, end) = directory.read_directory();
    let entries = entries.collect().await;
    end.await
        .map_err(|code| failed(&format!("list {what}"), code))?;
    Ok(entries)
}

/// Returns whether `path` exists in `directory`.
async fn exists(directory: &Descriptor, path: &str) -> Result<bool> {
    match directory.stat_at(PathFlags::empty(), path.to_owned()).await {
        Ok(_) => Ok(true),
        Err(ErrorCode::NoEntry | ErrorCode::NotDirectory) => Ok(false),
        Err(code) => Err(failed(&format!("read `{path}`"), code)),
    }
}

/// Returns the bytes of the file `path` in `directory`, or `None` if it does not exist.
async fn read(directory: &Descriptor, path: &str) -> Result<Option<Vec<u8>>> {
    let opened = directory
        .open_at(
            PathFlags::empty(),
            path.to_owned(),
            OpenFlags::empty(),
            DescriptorFlags::READ,
        )
        .await;
    let file = match opened {
        Ok(file) => file,
        Err(ErrorCode::NoEntry | ErrorCode::NotDirectory) => return Ok(None),
        Err(code) => return Err(failed(&format!("read `{path}`"), code)),
    };
    let (stream, end) = file.read_via_stream(0);
    let bytes = stream.collect().await;
    end.await
        .map_err(|code| failed(&format!("read `{path}`"), code))?;
    Ok(Some(bytes))
}

/// Writes `bytes` to `file` at `offset`.
async fn write(file: &Descriptor, offset: u64, bytes: Vec<u8>) -> Result<()> {
    let (mut writer, reader) = wasip3::wit_stream::new::<u8>();
    let done = file.write_via_stream(reader, offset);
    let fed = async move {
        let rest = writer.write_all(bytes).await;
        drop(writer);
        rest.is_empty()
    };
    let (whole, done) = futures::join!(fed, async { done.await });
    done.map_err(|code| failed("write a guest's file", code))?;
    if !whole {
        return Err(Error::Retry("guest file was not fully written".into()));
    }
    Ok(())
}

/// Removes the directory `path` in `directory`, and everything in it.
fn remove(directory: &Descriptor, path: String) -> Pin<Box<dyn Future<Output = Result<()>> + '_>> {
    Box::pin(async move {
        let listed = directory
            .open_at(
                PathFlags::empty(),
                path.clone(),
                OpenFlags::DIRECTORY,
                DescriptorFlags::READ,
            )
            .await
            .map_err(|code| failed(&format!("open `{path}`"), code))?;
        for entry in entries(&listed, &format!("`{path}`")).await? {
            let inner = format!("{path}/{}", entry.name);
            if matches!(entry.type_, DescriptorType::Directory) {
                remove(directory, inner).await?;
            } else {
                let removed = directory.unlink_file_at(inner.clone()).await;
                removed.map_err(|code| failed(&format!("delete `{inner}`"), code))?;
            }
        }
        let removed = directory.remove_directory_at(path.clone()).await;
        removed.map_err(|code| failed(&format!("delete `{path}`"), code))
    })
}
