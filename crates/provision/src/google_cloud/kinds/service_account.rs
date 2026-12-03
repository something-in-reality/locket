//! The service account the locket's store hosts in a project run as, `<locket>-store`, marked as
//! the locket's by its description. Every other service account of the project is left: the one
//! `deploy` runs as, the project's own, and another locket's.

use super::{GoogleCloud, Key, declared};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::http::Call;

/// The service account of the locket's store hosts, keyed by its account id.
#[derive(Debug, Clone, Copy)]
pub struct ServiceAccount;

impl Kind for ServiceAccount {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = ();

    const NAME: &'static str = "service_account";

    /// The service account, where a store host runs in the project.
    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<()>)>, Refused> {
        let (locket, hosts) = declared(cx)?;
        Ok(hosts
            .iter()
            .any(|host| host.store)
            .then(|| (Key::Marked(locket.account()), Known::Now(())))
            .into_iter()
            .collect())
    }

    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<()>)]) -> Call<Listing<Self>> {
        let held = c.service_account().await?.map(|email| Held {
            key: Key::Marked(c.locket.account()),
            id: email,
            state: (),
        });
        Ok(Listing {
            held: held.into_iter().collect(),
            ..Listing::default()
        })
    }

    async fn create(c: &Client<'_, Self>, key: &Key, _: &()) -> Call<Held<Self>> {
        Ok(Held {
            key: key.clone(),
            id: c.insert_service_account().await?,
            state: (),
        })
    }

    async fn update(_: &Client<'_, Self>, _: &Held<Self>, _: &()) -> Call<Held<Self>> {
        unreachable!("a service account has no field")
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        c.delete_service_account(&held.id).await
    }
}
