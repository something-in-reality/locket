//! The Mac's guests, as one request reaches them: the directory of guests and the directory of
//! images, each a `wasi:filesystem` grant.

use std::future::Future;
use std::pin::Pin;

use locket::filesystem::failed;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::machine::Machine;
use locket::schema::{Error, Result};
use provider::disk::Stamp;
use provider::{Held, Kind, image};
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, DirectoryEntry, ErrorCode, OpenFlags, PathFlags,
};

use crate::guest::{self, DISK, Found, MADE, Made, PART};

/// The Mac, for one request: its directory of guests, the images, and the locket's id.
#[derive(Debug)]
pub(crate) struct Mac {
    guests: Descriptor,
    images: Descriptor,
    locket: Id<Locket>,
}

impl Mac {
    /// Returns the guests in the directory granted at `guests`, made from the images in the one
    /// granted at `images`, for the locket `locket`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where either directory is not granted.
    pub(crate) fn new(guests: &str, images: &str, locket: Id<Locket>) -> Result<Mac> {
        Ok(Mac {
            guests: locket::filesystem::directory(guests)?,
            images: locket::filesystem::directory(images)?,
            locket,
        })
    }

    /// Returns each guest's directory, as it is read.
    async fn found(&self) -> Result<Vec<Found>> {
        let mut found = Vec::new();
        for entry in entries(&self.guests, "the guests").await? {
            if !matches!(entry.type_, DescriptorType::Directory) {
                continue;
            }
            let host = entry.name;
            let made = read(&self.guests, &format!("{host}/{MADE}")).await?;
            let made = made.and_then(|made| serde_json::from_slice::<Made>(&made).ok());
            let disk = exists(&self.guests, &format!("{host}/{DISK}")).await?;
            found.push(Found { host, made, disk });
        }
        Ok(found)
    }

    /// Returns the host of each guest the locket made.
    pub(crate) async fn hosts(&self) -> Result<Vec<String>> {
        let held = guest::held(&self.found().await?, &self.locket);
        let made = held.into_iter().filter(|held| held.owned);
        Ok(made.map(|held| held.thing.host).collect())
    }

    /// Makes the guest `machine`, and returns it as made.
    async fn make(&self, machine: Machine) -> Result<Machine> {
        let host = machine.host.clone();
        guest::name(&host)?;
        guest::settings(&machine)?;
        if exists(&self.guests, &format!("{host}/{DISK}")).await? {
            return Err(Error::Reject(format!("guest `{host}` has a disk")));
        }
        match self.guests.create_directory_at(host.clone()).await {
            Ok(()) | Err(ErrorCode::Exist) => {}
            Err(code) => return Err(failed(&format!("make guest `{host}`"), code)),
        }
        let mut image = image::open(&self.images, &machine.image).await?;
        let (create, flags) = (
            OpenFlags::CREATE | OpenFlags::TRUNCATE,
            DescriptorFlags::WRITE,
        );
        let (part_path, disk_path) = (format!("{host}/{PART}"), format!("{host}/{DISK}"));
        let part = open(&self.guests, &part_path, create, flags).await?;
        let mut stamp = Stamp::new(&machine.credential);
        let unstamped = |error: std::io::Error| {
            Error::Reject(format!(
                "image `{}` takes no credential: {error}",
                machine.image
            ))
        };
        while let Some(bytes) = image.next().await? {
            for (at, run) in stamp.take(bytes).map_err(unstamped)? {
                if run.iter().any(|&byte| byte != 0) {
                    write(&part, at, run).await?;
                }
            }
        }
        stamp.finish().map_err(unstamped)?;
        let writing = |code| failed(&format!("write the disk of guest `{host}`"), code);
        part.set_size(image.size()).await.map_err(writing)?;
        part.sync_data().await.map_err(writing)?;
        drop(part);
        let made = Made::of(&machine, &provider::owner(&self.locket));
        let json = serde_json::to_vec(&made).expect("what a guest is made as serializes to JSON");
        let file = open(&self.guests, &format!("{host}/{MADE}"), create, flags).await?;
        write(&file, 0, json).await?;
        drop(file);
        let renamed = self
            .guests
            .rename_at(part_path, &self.guests, disk_path)
            .await;
        renamed.map_err(writing)?;
        Ok(made.machine(host))
    }

    /// Deletes the guest `host` with its directory, where the locket made it.
    async fn delete(&self, host: &str) -> Result<()> {
        guest::name(host)?;
        let found = self.found().await?;
        match found.into_iter().find(|found| found.host == host) {
            None => Ok(()),
            Some(found) if guest::ours(&found, &self.locket) => {
                remove(&self.guests, host.to_owned()).await
            }
            Some(_) => Err(Error::Reject(format!(
                "guest `{host}` was not made by this locket"
            ))),
        }
    }
}

/// The Mac's guests: each made once, and deleted with its directory.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Guests;

impl Kind for Guests {
    type Account = Mac;
    type Resource = Machine;

    fn resource(machine: &Machine) -> Resource {
        guest::resource(machine)
    }

    /// Returns `stated`: what a guest runs, and how much of the Mac, its systems decide, so a
    /// guest held is left whatever is stated of it.
    fn as_stated(_: &Machine, stated: &Machine) -> Machine {
        stated.clone()
    }

    async fn list(mac: &Mac, stated: &[Machine]) -> Result<Vec<Held<Machine>>> {
        guest::check(stated)?;
        Ok(guest::held(&mac.found().await?, &mac.locket))
    }

    async fn create(mac: &Mac, machine: &Machine) -> Result<Machine> {
        mac.make(machine.clone()).await
    }

    async fn update(_: &Mac, _: &Machine, to: &Machine) -> Result<Machine> {
        Err(Error::Reject(format!(
            "guest `{}` is made once, and its Mac's system changes it",
            to.host
        )))
    }

    async fn delete(mac: &Mac, machine: &Machine) -> Result<()> {
        mac.delete(&machine.host).await
    }
}

/// Opens `path` of `directory`.
async fn open(
    directory: &Descriptor,
    path: &str,
    open: OpenFlags,
    flags: DescriptorFlags,
) -> Result<Descriptor> {
    let opened = directory
        .open_at(PathFlags::empty(), path.to_owned(), open, flags)
        .await;
    opened.map_err(|code| failed(&format!("open `{path}`"), code))
}

/// Returns the entries of `directory`, which `what` names.
async fn entries(directory: &Descriptor, what: &str) -> Result<Vec<DirectoryEntry>> {
    let (entries, end) = directory.read_directory();
    let entries = entries.collect().await;
    end.await
        .map_err(|code| failed(&format!("list {what}"), code))?;
    Ok(entries)
}

/// Returns whether `directory` holds `path`.
async fn exists(directory: &Descriptor, path: &str) -> Result<bool> {
    match directory.stat_at(PathFlags::empty(), path.to_owned()).await {
        Ok(_) => Ok(true),
        Err(ErrorCode::NoEntry | ErrorCode::NotDirectory) => Ok(false),
        Err(code) => Err(failed(&format!("read `{path}`"), code)),
    }
}

/// Returns the bytes of the file `path` of `directory`, or `None` where it holds none.
async fn read(directory: &Descriptor, path: &str) -> Result<Option<Vec<u8>>> {
    let flags = DescriptorFlags::READ;
    let file = match directory
        .open_at(
            PathFlags::empty(),
            path.to_owned(),
            OpenFlags::empty(),
            flags,
        )
        .await
    {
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

/// Writes `bytes` at `offset` of `file`.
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
        return Err(Error::Retry("a guest's file was not written whole".into()));
    }
    Ok(())
}

/// Removes `path` of `directory`, a directory, with all it holds.
fn remove(directory: &Descriptor, path: String) -> Pin<Box<dyn Future<Output = Result<()>> + '_>> {
    Box::pin(async move {
        let listed = open(
            directory,
            &path,
            OpenFlags::DIRECTORY,
            DescriptorFlags::READ,
        )
        .await?;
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
