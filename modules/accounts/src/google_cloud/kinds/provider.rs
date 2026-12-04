//! The provider of a host's bucket in the locket's pool, `<host>-<name>`, marked as the host's by
//! its description: an OIDC provider whose JWKS holds the public key of the host's P-256 key of
//! the bucket's name, which admits a token of its own subject alone
//! ([`federation`](crate::google_cloud::federation)). Google keeps a deleted provider's id for 30
//! days, so it is never deleted: once nothing declares it, it is disabled, and declared again
//! enabled.

use serde::Serialize;

use super::{GoogleCloud, Key, written, written_key};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused, Undeclared};
use crate::google_cloud::Client as Project;
use crate::google_cloud::federation::{self, Settings};
use crate::http::{Call, Failure};
use crate::mark;

/// The provider of a host's bucket, by `<host>/<name>`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PoolProvider;

/// A provider's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ProviderState {
    /// Whether it is disabled, so it admits no token.
    pub(crate) disabled: bool,
    /// The issuer it takes a token of.
    pub(crate) issuer: Option<String>,
    /// Its JWK Set; `None` for none, or for a text that is not one of EC keys.
    pub(crate) jwks: Option<federation::Jwks>,
    /// Its attribute condition.
    pub(crate) condition: Option<String>,
}

impl ProviderState {
    /// Returns what a provider is set to of this state.
    fn settings(&self) -> Settings<'_> {
        Settings {
            disabled: self.disabled,
            issuer: self.issuer.as_deref().unwrap_or_default(),
            jwks: self.jwks.as_ref(),
            condition: self.condition.as_deref().unwrap_or_default(),
        }
    }
}

/// Returns `provider` as held, when it is marked as a host's of `c`'s locket, keyed by the host
/// and the bucket's name its id holds.
fn held(c: &Project, provider: &federation::Held) -> Option<Held<PoolProvider>> {
    let (id, host) = provider.description.as_deref().and_then(mark::marked)?;
    let host = host.filter(|_| id == c.locket.id)?;
    let name = provider.id().strip_prefix(host)?.strip_prefix('-')?;
    let oidc = provider.oidc.as_ref();
    Some(Held {
        key: Key::Marked(format!("{host}/{name}")),
        id: provider.id().to_owned(),
        state: ProviderState {
            disabled: provider.disabled,
            issuer: oidc.and_then(|oidc| oidc.issuer_uri.clone()),
            jwks: (oidc.and_then(|oidc| oidc.jwks_json.as_deref()))
                .and_then(|text| serde_json::from_str(text).ok()),
            condition: provider.attribute_condition.clone(),
        },
    })
}

/// Returns `provider` as held, or why it is not the locket's.
fn ours(c: &Project, provider: &federation::Held) -> Call<Held<PoolProvider>> {
    held(c, provider).ok_or_else(|| {
        Failure::Refused(format!("provider `{}` is not the locket's", provider.id()))
    })
}

impl Kind for PoolProvider {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = ProviderState;

    const NAME: &'static str = "provider";
    const AFTER: &[&'static str] = &["pool"];
    const UNDECLARED: Undeclared<ProviderState> = Undeclared::Retire(|held| ProviderState {
        disabled: true,
        ..held.clone()
    });

    /// The provider of each bucket the locket's hosts state in the project, enabled, admitting
    /// its subject's tokens signed by the host's key of its name.
    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<ProviderState>)>, Refused> {
        Ok(written(cx)?
            .into_iter()
            .map(|bucket| {
                let subject = bucket.subject();
                let state = ProviderState {
                    disabled: false,
                    issuer: Some(federation::ISSUER.to_owned()),
                    jwks: Some(federation::jwks(&bucket.key, &subject)),
                    condition: Some(federation::condition(&subject)),
                };
                (written_key(bucket), Known::Now(state))
            })
            .collect())
    }

    /// Lists each provider of the locket's pool marked as a host's of the locket; none while the
    /// project holds no pool of the locket's.
    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<ProviderState>)]) -> Call<Listing<Self>> {
        if c.read_pool().await?.is_none() {
            return Ok(Listing::default());
        }
        let providers = c.list_providers().await?;
        Ok(Listing {
            held: providers
                .iter()
                .filter_map(|held_| held(c, held_))
                .collect(),
            ..Listing::default()
        })
    }

    /// Disabling one makes its host's token admitted no longer.
    fn effect(_: &Key, _: &ProviderState, desired: Option<&ProviderState>) -> Option<&'static str> {
        desired
            .is_some_and(|desired| desired.disabled)
            .then_some("its host's token is admitted no longer")
    }

    async fn create(c: &Client<'_, Self>, key: &Key, desired: &ProviderState) -> Call<Held<Self>> {
        let Key::Marked(stated) = key else {
            unreachable!("a declared provider is marked")
        };
        let (host, name) = stated
            .split_once('/')
            .expect("a provider is keyed `<host>/<name>`");
        let id = federation::subject(host, name);
        let created = c.create_provider(&id, host, &desired.settings()).await?;
        ours(c, &created)
    }

    async fn update(
        c: &Client<'_, Self>,
        held: &Held<Self>,
        desired: &ProviderState,
    ) -> Call<Held<Self>> {
        let set = c.set_provider(&held.id, &desired.settings()).await?;
        ours(c, &set)
    }
}
