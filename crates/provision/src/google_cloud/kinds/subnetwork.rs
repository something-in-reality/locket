//! The subnets of a custom-mode network of no mark, which nothing declares: each is deleted
//! before its network. An auto-mode network's subnets go with it.

use super::{Found, GoogleCloud, Key, marked};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::{Collection, last};
use crate::http::{Call, Failure};

/// A subnet of a custom-mode network of no mark, by its region.
#[derive(Debug, Clone, Copy)]
pub struct Subnetwork;

impl Kind for Subnetwork {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = ();

    const NAME: &'static str = "subnetwork";
    const AFTER: &[&'static str] = &["network"];

    fn desired(_: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<()>)>, Refused> {
        Ok(Vec::new())
    }

    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<()>)]) -> Call<Listing<Self>> {
        let networks = c.project_networks().await?;
        let custom = networks.into_iter().filter(|network| {
            marked(network.description.as_deref()).is_none()
                && network.auto_create_subnetworks == Some(false)
        });
        c.sorted(custom.flat_map(|network| network.subnetworks).map(|link| {
            let region = link
                .split("/regions/")
                .nth(1)
                .and_then(|rest| rest.split('/').next())
                .unwrap_or_default()
                .to_owned();
            let name = last(&link).to_owned();
            Found {
                id: format!("{region}/{name}"),
                location: Some(region),
                mark: None,
                google: false,
                own: None,
                state: (),
                name,
            }
        }))
    }

    async fn create(_: &Client<'_, Self>, _: &Key, _: &()) -> Call<Held<Self>> {
        unreachable!("nothing declares a subnetwork")
    }

    async fn update(_: &Client<'_, Self>, _: &Held<Self>, _: &()) -> Call<Held<Self>> {
        unreachable!("nothing declares a subnetwork")
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        let (region, name) = held
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("subnetwork `{}` has no region", held.key)))?;
        c.remove(Collection::Subnetwork, Some(region), name).await
    }
}
