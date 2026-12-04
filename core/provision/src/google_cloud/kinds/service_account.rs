//! The service account the locket's store hosts in a project run as, `<locket>-store`, marked as
//! the locket's by its description. Every other service account of the project is left: the one
//! `deploy` runs as, the project's own, and another locket's.

use google_cloud_gax::paginator::ItemPaginator as _;
use google_cloud_iam_admin_v1::model;

use super::{GoogleCloud, Key, declared};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::called;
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

    /// Lists the locket's service account, when the project holds it marked the locket's.
    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<()>)]) -> Call<Listing<Self>> {
        let iam = &c.clients().await?.iam;
        let mut accounts = iam
            .list_service_accounts()
            .set_name(format!("projects/{}", c.project))
            .by_item();
        let email = c.locket.email(&c.project);
        let mut listing = Listing::default();
        while let Some(account) = accounts.next().await {
            let account = called(account)?;
            if account.email == email && c.locket.owns(Some(&account.description)) {
                listing.held.push(Held {
                    key: Key::Marked(c.locket.account()),
                    id: account.email,
                    state: (),
                });
            }
        }
        Ok(listing)
    }

    async fn create(c: &Client<'_, Self>, key: &Key, _: &()) -> Call<Held<Self>> {
        let account = model::ServiceAccount::new()
            .set_display_name(c.locket.account())
            .set_description(c.locket.mark());
        let created = (c.clients().await?.iam)
            .create_service_account()
            .set_name(format!("projects/{}", c.project))
            .set_account_id(c.locket.account())
            .set_service_account(account)
            .send()
            .await;
        Ok(Held {
            key: key.clone(),
            id: called(created)?.email,
            state: (),
        })
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        let deleted = (c.clients().await?.iam)
            .delete_service_account()
            .set_name(format!(
                "projects/{}/serviceAccounts/{}",
                c.project, held.id
            ))
            .send()
            .await;
        called(deleted)
    }
}
