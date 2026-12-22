//! The Google Cloud project, as accessed by one request, and its buckets.

use http::Method;
use infrastructure::http::json;
use infrastructure::{Found, Kind};
use locket::schema;
use locket::schema::provider::Resource;
use serde::de::IgnoredAny;
use serde_json::json;

use crate::bucket::{self, Stored};
use crate::client::{Client, STORAGE};
use crate::error::{Error, Result};
use crate::machine::Locket;
use crate::pool::{self, Binding, Pool};
use crate::wire::{self, Key};

/// The project, for one request: its client and the locket.
#[derive(Debug)]
pub(crate) struct Project {
    client: Client,
    locket: Locket,
}

impl Project {
    /// Returns the client of the project's APIs.
    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    /// Returns the locket for which the project's resources are created.
    pub(crate) fn locket(&self) -> &Locket {
        &self.locket
    }

    /// Returns the project's number, which workload identity's IAM uses to name the project.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Project`] if Resource Manager has no project with the client's id.
    pub(crate) async fn number(&self) -> Result<String> {
        let url = format!(
            "https://cloudresourcemanager.googleapis.com/v3/projects/{}",
            self.client.project()
        );
        let found: Option<serde_json::Value> = self.client.find(&url).await?;
        let name = found.as_ref().and_then(|found| found["name"].as_str());
        let number = name.and_then(|name| name.strip_prefix("projects/"));
        number.map(str::to_owned).ok_or_else(|| Error::Project {
            project: self.client.project().to_owned(),
        })
    }

    /// Creates the project `project` for `locket`, accessed as the service account of `key`.
    pub(crate) fn new(project: String, key: Key, locket: Locket) -> Project {
        Project {
            client: Client::new(project, key),
            locket,
        }
    }

    /// Returns the project's Cloud Storage buckets.
    async fn buckets(&self) -> Result<Vec<wire::Bucket>> {
        let url = format!("{STORAGE}b?project={}", self.client.project());
        self.client.list::<Vec<_>>(&url).await
    }
}

/// What the project's buckets need: each bucket, the locket's workload identity pool, and each
/// writer's binding to its bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stores {
    /// A Cloud Storage bucket.
    Bucket(Stored),
    /// The locket's workload identity pool, with a provider for each writer.
    Pool(Pool),
    /// A writer's binding to its bucket.
    Binding(Binding),
}

/// The project's buckets for hosts' services and the locket, each a Cloud Storage bucket, with the
/// workload identity pool and bindings through which their writers write them ([`pool`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Buckets;

impl Kind for Buckets {
    type Account = Project;
    type Configured = Stores;
    type Existing = Stores;
    type Content = ();
    type Listed = pool::Deleted;

    fn resource(stores: &Stores) -> Resource {
        match stores {
            Stores::Bucket(stored) => bucket::resource(stored),
            Stores::Pool(pool) => pool::resource(pool),
            Stores::Binding(binding) => pool::bound(binding),
        }
    }

    /// Lists the project's buckets, the locket's pool, and the bindings of the buckets that
    /// `configured` binds.
    async fn list(
        project: &Project,
        configured: &[Stores],
    ) -> schema::Result<(Vec<Found<Stores>>, pool::Deleted)> {
        let buckets = project.buckets().await?;
        let buckets = (buckets.iter()).map(|listed| bucket::found(listed, &project.locket));
        let (pool, deleted) = pool::listed(project).await?;
        let bound = configured.iter().filter_map(|stores| match stores {
            Stores::Binding(binding) => Some(binding),
            Stores::Bucket(_) | Stores::Pool(_) => None,
        });
        let bindings = pool::bindings_of(project, bound).await?;
        let found = (buckets.map(|found| found.map(Stores::Bucket)))
            .chain(pool.map(|found| found.map(Stores::Pool)))
            .chain(bindings.into_iter().map(|found| found.map(Stores::Binding)));
        Ok((found.collect(), deleted))
    }

    async fn create(
        project: &Project,
        deleted: &pool::Deleted,
        stores: &Stores,
        (): (),
    ) -> schema::Result<()> {
        match stores {
            Stores::Bucket(stored) => {
                let url = format!("{STORAGE}b?project={}", project.client.project());
                let body = bucket::insert(stored, &project.locket);
                let _: IgnoredAny = project.client.call(Method::POST, &url, json(&body)).await?;
            }
            Stores::Pool(pool) => pool::create(project, deleted, pool).await?,
            Stores::Binding(binding) => pool::bind(project, binding).await?,
        }
        Ok(())
    }

    /// Changes `from` to `to`: a bucket's storage class, the pool's providers, or a writer's
    /// binding.
    ///
    /// # Errors
    ///
    /// The error of [`bucket::moved`] for a bucket whose location would change, and the errors of
    /// the requests.
    ///
    /// # Panics
    ///
    /// Panics if `from` and `to` are of different kinds. A plan updates a thing only from one of
    /// its own kind and name.
    async fn update(
        project: &Project,
        deleted: &pool::Deleted,
        from: &Stores,
        to: &Stores,
    ) -> schema::Result<()> {
        match (from, to) {
            (Stores::Bucket(from), Stores::Bucket(to)) => {
                bucket::moved(from, to)?;
                let url = format!("{STORAGE}b/{}", to.name);
                let class = json!({ "storageClass": to.class });
                let _: IgnoredAny = project
                    .client
                    .call(Method::PATCH, &url, json(&class))
                    .await?;
            }
            (Stores::Pool(from), Stores::Pool(to)) => {
                pool::update(project, deleted, from, to).await?
            }
            (Stores::Binding(_), Stores::Binding(binding)) => pool::bind(project, binding).await?,
            (from, to) => unreachable!("a plan updates {from:?} to {to:?}, of another kind"),
        }
        Ok(())
    }

    async fn delete(project: &Project, _: &pool::Deleted, stores: &Stores) -> schema::Result<()> {
        match stores {
            Stores::Bucket(stored) => {
                let url = format!("{STORAGE}b/{}", stored.name);
                project.client.remove(&url).await?;
            }
            Stores::Pool(_) => pool::delete(project).await?,
            Stores::Binding(binding) => pool::unbind(project, binding).await?,
        }
        Ok(())
    }
}
