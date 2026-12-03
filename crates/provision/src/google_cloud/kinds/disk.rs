//! A disk no instance uses, of no mark, which nothing declares.

use super::{Found, GoogleCloud, Key, google, location, marked};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::Collection;
use crate::http::{Call, Failure};

/// A disk no instance uses, by its zone.
#[derive(Debug, Clone, Copy)]
pub struct Disk;

impl Kind for Disk {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = ();

    const NAME: &'static str = "disk";

    fn desired(_: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<()>)>, Refused> {
        Ok(Vec::new())
    }

    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<()>)]) -> Call<Listing<Self>> {
        let disks = c.project_disks().await?;
        let unused = disks.into_iter().filter(|(_, disk)| disk.users.is_empty());
        c.sorted(unused.map(|(scope, disk)| {
            let zone = location(disk.zone.as_deref(), &scope);
            let name = disk.name.clone().unwrap_or_default();
            Found {
                id: format!("{zone}/{name}"),
                location: Some(zone),
                mark: marked(disk.description.as_deref()),
                google: google(disk.labels.keys()),
                own: None,
                state: (),
                name,
            }
        }))
    }

    async fn create(_: &Client<'_, Self>, _: &Key, _: &()) -> Call<Held<Self>> {
        unreachable!("nothing declares a disk")
    }

    async fn update(_: &Client<'_, Self>, _: &Held<Self>, _: &()) -> Call<Held<Self>> {
        unreachable!("nothing declares a disk")
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        let (zone, name) = held
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("disk `{}` has no zone", held.key)))?;
        c.remove(Collection::Disk, Some(zone), name).await
    }
}
