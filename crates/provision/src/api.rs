//! [`Api`]: the calls the pass makes of a provider's client for the kinds the provider holds.
//!
//! Each provider module implements it on its `Client`, with the provider's wire behind it: its
//! requests, its answers read into [`Listed`], its paging and its errors read into a
//! [`Failure`]. The plan and the pass reach a provider through nothing else, but Google's
//! instance lifecycle (staging an image, an instance's create, delete and machine type).

use serde_json::Value as Json;

use crate::http::Call;
use crate::plan::{Fields, Listed};

/// The calls of one provider's client.
pub(crate) trait Api {
    /// The provider's kind of resource.
    type Kind;

    /// Lists every resource the account holds of the kinds its files declare, and of `owned`,
    /// the kinds the cluster owns or has begun to create in it, each with the fields its
    /// declaration states as the provider holds them. A resource owned and not listed is gone.
    async fn read(&self, owned: &[&Self::Kind]) -> Call<Vec<Listed>>;

    /// Creates `kind` with `fields`, marked where its kind holds the cluster's id, and returns
    /// its id.
    async fn create(&self, kind: &Self::Kind, fields: &Fields<Json>) -> Call<String>;

    /// Sets `fields` of `kind`, held as `id`, and returns its id.
    async fn update(&self, kind: &Self::Kind, id: &str, fields: &Fields<Json>) -> Call<String>;

    /// Writes the cluster's id on `kind`, held as `id`, where its kind holds one, and returns its
    /// id. A provider that holds no free field for it writes nothing.
    async fn mark(&self, _: &Self::Kind, id: &str) -> Call<String> {
        Ok(id.to_owned())
    }

    /// Deletes `kind`, held as `id`, and returns its id.
    async fn delete(&self, kind: &Self::Kind, id: &str) -> Call<String>;
}
