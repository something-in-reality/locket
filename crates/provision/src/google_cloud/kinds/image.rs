//! An image of no mark, which nothing declares. The locket's own images are those it keeps for
//! its instances, deleted with its network ([`Network`](super::Network)), and what an
//! interrupted creation staged ([`Staging`](super::Staging)).

use super::{Found, GoogleCloud, Key, google, marked};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::Collection;
use crate::http::Call;

/// An image of no mark.
#[derive(Debug, Clone, Copy)]
pub struct Image;

impl Kind for Image {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = ();

    const NAME: &'static str = "image";

    fn desired(_: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<()>)>, Refused> {
        Ok(Vec::new())
    }

    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<()>)]) -> Call<Listing<Self>> {
        let images = c.project_images().await?;
        c.sorted(images.into_iter().map(|image| {
            let name = image.name.clone().unwrap_or_default();
            Found {
                id: name.clone(),
                location: None,
                mark: marked(image.description.as_deref()),
                google: google(image.labels.keys()),
                own: None,
                state: (),
                name,
            }
        }))
    }

    async fn create(_: &Client<'_, Self>, _: &Key, _: &()) -> Call<Held<Self>> {
        unreachable!("nothing declares an image")
    }

    async fn update(_: &Client<'_, Self>, _: &Held<Self>, _: &()) -> Call<Held<Self>> {
        unreachable!("nothing declares an image")
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        c.remove(Collection::Image, None, &held.id).await
    }
}
