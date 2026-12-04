//! [`open`]: the accounts of `accounts/`, each read as its provider's grammar and reached through
//! its client.

use std::collections::BTreeMap;

use secrecy::SecretString;

use crate::cloudflare::{self, Cloudflare};
use crate::engine::{Accounts, Error, Provider, read};
use crate::github::{self, Github};
use crate::google_cloud::{self, GoogleCloud, Images};
use crate::http::{Call, Failure};
use crate::locket::Locket;
use crate::resend::{self, Resend};

/// Returns the accounts of `files`, each by its provider's name and its own, as TOML tables, of
/// `locket`, none when its hosts did not evaluate. Each provider's client is opened with the
/// token `token` gives of it: a Google Cloud project's with `images` as its hosts' disks, its
/// file's number and the buckets the locket's hosts state in it, and a zone's reading the records
/// the locket marks. A project and a zone, whose objects derive from
/// the locket's hosts, are not read without the locket.
///
/// # Errors
///
/// [`Error::File`] if a file breaks its provider's grammar; [`Error::Provider`] if no provider
/// has the name.
pub fn open<'c>(
    files: &BTreeMap<(String, String), toml::Table>,
    locket: Option<Locket>,
    token: impl Fn(&str) -> Call<SecretString>,
    images: Option<&'c dyn Images>,
) -> Result<Accounts<'c>, Error> {
    let owner = locket.as_ref().map(|locket| locket.owner.clone());
    let mut stated: BTreeMap<String, google_cloud::Stated> = BTreeMap::new();
    for (host, declared) in locket.iter().flat_map(|locket| &locket.hosts) {
        for (name, bucket) in &declared.requirements.buckets {
            (stated.entry(bucket.project.clone()).or_default())
                .insert((host.to_string(), name.to_string()), bucket.every);
        }
    }
    let mut accounts = Accounts::new(locket);
    for ((provider, account), table) in files {
        match provider.as_str() {
            Cloudflare::NAME => {
                let file = read::<Cloudflare>(account, table)?;
                let client = match &owner {
                    None if !cloudflare::r2::names(account) => Err(unevaluated()),
                    _ => token(provider).map(|token| {
                        let id = owner.as_ref().map(|owner| owner.id.as_str());
                        cloudflare::kinds::Access::new(account, &file, token, cloudflare::API, id)
                    }),
                };
                accounts.add::<Cloudflare>(account, file, client)?;
            }
            Github::NAME => {
                let file = read::<Github>(account, table)?;
                let client = token(provider).map(|token| github::Client::new(account, token));
                accounts.add::<Github>(account, file, client)?;
            }
            GoogleCloud::NAME => {
                let file = read::<GoogleCloud>(account, table)?;
                let client = match &owner {
                    Some(owner) => token(provider).and_then(|token| {
                        let client =
                            google_cloud::Client::new(account, owner.clone(), &token, images)?;
                        let stated = stated.get(account).cloned().unwrap_or_default();
                        Ok(client.with_buckets(file.number, stated))
                    }),
                    None => Err(unevaluated()),
                };
                accounts.add::<GoogleCloud>(account, file, client)?;
            }
            Resend::NAME => {
                let file = read::<Resend>(account, table)?;
                let client = token(provider).map(|token| resend::Client::new(&token));
                accounts.add::<Resend>(account, file, client)?;
            }
            _ => {
                return Err(Error::Provider {
                    provider: provider.clone(),
                });
            }
        }
    }
    Ok(accounts)
}

/// Returns why an account whose objects derive from the locket's hosts is not read without them.
fn unevaluated() -> Failure {
    Failure::Unknown(String::from(
        "not read: its objects derive from the locket's hosts, which did not evaluate",
    ))
}
