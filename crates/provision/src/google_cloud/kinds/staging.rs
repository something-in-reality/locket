//! What an interrupted creation of a host's instance staged: its volume's image and its staging
//! bucket, which nothing declares. The next creation of the instance deletes them first.

use std::collections::BTreeMap;

use serde::Serialize;

use super::{GoogleCloud, Key};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::staging::staging;
use crate::http::Call;

/// What the creation of a host's instance staged, by the host.
#[derive(Debug, Clone, Copy)]
pub struct Staging;

/// What a creation staged: an image, a bucket, or both.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct StagingState {
    /// The volume's image.
    pub image: Option<String>,
    /// The staging bucket.
    pub bucket: Option<String>,
}

impl Kind for Staging {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = StagingState;

    const NAME: &'static str = "staging";

    fn desired(_: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<StagingState>)>, Refused> {
        Ok(Vec::new())
    }

    /// Lists each of the locket's images labelled with a host, and each of its staging buckets,
    /// one object per host.
    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<StagingState>)]) -> Call<Listing<Self>> {
        let (images, buckets) = futures_util::try_join!(c.read_images(), c.read_buckets())?;
        let images = images
            .iter()
            .filter(|image| c.locket.owns(image.description.as_deref()));
        let mut staged: BTreeMap<String, StagingState> = BTreeMap::new();
        for image in images {
            if let Some(host) = staging(image) {
                staged
                    .entry(host.to_owned())
                    .or_default()
                    .image
                    .clone_from(&image.name);
            }
        }
        for (host, bucket) in c.staging_buckets(buckets) {
            staged.entry(host).or_default().bucket = Some(bucket);
        }
        Ok(Listing {
            held: (staged.into_iter())
                .map(|(host, state)| Held {
                    key: Key::Marked(host.clone()),
                    id: host,
                    state,
                })
                .collect(),
            ..Listing::default()
        })
    }

    async fn create(_: &Client<'_, Self>, _: &Key, _: &StagingState) -> Call<Held<Self>> {
        unreachable!("nothing declares a staging")
    }

    async fn update(_: &Client<'_, Self>, _: &Held<Self>, _: &StagingState) -> Call<Held<Self>> {
        unreachable!("nothing declares a staging")
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        c.unstage(&held.id).await
    }
}
