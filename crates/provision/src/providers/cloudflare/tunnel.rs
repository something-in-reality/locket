//! Cloudflare Tunnel: the account's one tunnel, with the secret the caller supplies, and its
//! configuration, whose ingress routes each hostname to the caller's service.

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::client::{Client, types};
use super::{InAccount, Named, Position, name, paginate, refused};
use crate::pass::Pass;
use crate::resource::{Api, Resource};
use crate::{Result, Tunnel};

/// The service of the ingress rule that answers a request no hostname matches.
const NOT_FOUND: &str = "http_status:404";

/// Brings the account's tunnels to `tunnel` alone, then its configuration. Returns its id when
/// the account holds it.
pub(super) async fn reconcile(
    pass: &mut Pass,
    account: &InAccount<'_>,
    tunnel: &Tunnel,
) -> Result<Option<Uuid>> {
    let declared = Named::new(
        tunnel.name.clone(),
        types::CloudflareTunnelCreateACloudflareTunnelBody {
            config_src: Some(types::TunnelConfigSrc::Cloudflare),
            name: types::TunnelTunnelName(tunnel.name.clone()),
            tunnel_secret: Some(types::TunnelTunnelSecret(
                BASE64_STANDARD.encode(tunnel.secret.expose_secret()),
            )),
        },
    );
    let tunnels = Tunnels {
        account,
        name: &tunnel.name,
    };
    let observed = pass
        .reconcile::<CfdTunnel, _>(&tunnels, &[declared])
        .await?;
    let Some(held) = observed.iter().find(|held| held.key == tunnel.name) else {
        return Ok(None);
    };

    let id = held
        .id
        .parse()
        .map_err(refused(format!("read the id of tunnel {}", tunnel.name)))?;
    let in_tunnel = InTunnel {
        client: account.client,
        account: account.id,
        id,
        name: &tunnel.name,
    };
    pass.reconcile::<Configuration, _>(&in_tunnel, &[configuration(tunnel)])
        .await?;
    Ok(Some(id))
}

/// Returns the configuration that routes each hostname of `tunnel` to its service, and answers a
/// request no hostname matches with a 404.
fn configuration(tunnel: &Tunnel) -> <Configuration as Resource>::Declared {
    let rule = |hostname: Option<&String>, service: &str| types::TunnelIngressRule {
        hostname: hostname.cloned(),
        origin_request: None,
        path: None,
        service: service.to_owned(),
    };
    let ingress = tunnel
        .hostnames
        .iter()
        .map(|hostname| rule(Some(hostname), &tunnel.service))
        .chain([rule(None, NOT_FOUND)])
        .collect();
    Named::new(
        tunnel.name.clone(),
        types::CloudflareTunnelConfigurationPutConfigurationBody {
            config: Some(types::TunnelConfig {
                ingress,
                origin_request: None,
                warp_routing: None,
            }),
        },
    )
}

/// A tunnel as the API lists it, with the `tunnel_secret` its token carries.
#[derive(Serialize)]
struct Listed {
    #[serde(flatten)]
    tunnel: types::TunnelCfdTunnel,
    tunnel_secret: types::TunnelTunnelSecret,
}

/// The token cloudflared runs a tunnel with: the standard base64 of a JSON object whose `s` is
/// the tunnel's secret in the API's spelling.
#[derive(Deserialize)]
struct Token {
    #[serde(rename = "s")]
    tunnel_secret: types::TunnelTunnelSecret,
}

/// A Cloudflare Tunnel, `cfd_tunnel` in the API's paths. Its secret updates in place; its name
/// keys it and Cloudflare fixes its configuration source at creation. An account serves several
/// clusters, each with its own tunnel, so a tunnel outside the declaration stays.
struct CfdTunnel;

impl Resource for CfdTunnel {
    const NAME: &'static str = "tunnel";
    type Key = String;
    type Declared = Named<String, types::CloudflareTunnelCreateACloudflareTunnelBody>;
    type Observed = Named<String, Listed>;

    fn declared_key(declared: &Self::Declared) -> String {
        declared.key.clone()
    }

    fn observed_key(observed: &Self::Observed) -> String {
        observed.key.clone()
    }
}

/// The tunnels of an account named `name`: the caller's tunnel, whose token alone the pass reads.
struct Tunnels<'a> {
    /// The account.
    account: &'a InAccount<'a>,
    /// The tunnel's name.
    name: &'a str,
}

impl Tunnels<'_> {
    /// Returns the secret of the tunnel `id`, read from its token.
    async fn tunnel_secret(&self, id: &types::TunnelTunnelId) -> Result<types::TunnelTunnelSecret> {
        let operation = format!("get the token of tunnel {}", id.0);
        let token = self
            .account
            .client
            .cloudflare_tunnel_get_a_cloudflare_tunnel_token()
            .account_id(self.account.id)
            .tunnel_id(id.clone())
            .send()
            .await
            .map_err(refused(operation.clone()))?
            .into_inner()
            .result;
        let json = BASE64_STANDARD
            .decode(token.as_bytes())
            .map_err(refused(operation.clone()))?;
        let token: Token = serde_json::from_slice(&json).map_err(refused(operation))?;
        Ok(token.tunnel_secret)
    }
}

impl Api<CfdTunnel> for Tunnels<'_> {
    async fn list(&self) -> Result<Vec<<CfdTunnel as Resource>::Observed>> {
        let tunnels = paginate(|page| async move {
            let response = self
                .account
                .client
                .cloudflare_tunnel_list_cloudflare_tunnels()
                .account_id(self.account.id)
                .is_deleted(false)
                .name(types::TunnelTunnelName(self.name.to_owned()))
                .page(i64::from(page))
                .send()
                .await
                .map_err(refused("list tunnels"))?
                .into_inner();
            Ok((
                response.result,
                Position::of(response.result_info.as_ref())?,
            ))
        })
        .await?;
        let mut listed = Vec::new();
        for tunnel in tunnels
            .into_iter()
            .filter(|tunnel| tunnel.name.as_ref().is_some_and(|name| name.0 == self.name))
        {
            let id = tunnel
                .id
                .as_ref()
                .ok_or_else(|| refused("list tunnels")("a tunnel holds no id"))?;
            let tunnel_secret = self.tunnel_secret(id).await?;
            listed.push(Named::read(
                Listed {
                    tunnel,
                    tunnel_secret,
                },
                name,
            )?);
        }
        Ok(listed)
    }

    async fn create(&self, declared: &<CfdTunnel as Resource>::Declared) -> Result<()> {
        self.account
            .client
            .cloudflare_tunnel_create_a_cloudflare_tunnel()
            .account_id(self.account.id)
            .body(declared.model.clone())
            .send()
            .await
            .map_err(refused(format!("create tunnel {}", declared.key)))?;
        Ok(())
    }

    async fn update(
        &self,
        observed: &<CfdTunnel as Resource>::Observed,
        declared: &<CfdTunnel as Resource>::Declared,
    ) -> Result<()> {
        self.account
            .client
            .cloudflare_tunnel_update_a_cloudflare_tunnel()
            .account_id(self.account.id)
            .tunnel_id(observed.id.as_str())
            .body(types::CloudflareTunnelUpdateACloudflareTunnelBody {
                name: Some(declared.model.name.clone()),
                tunnel_secret: declared.model.tunnel_secret.clone(),
            })
            .send()
            .await
            .map_err(refused(format!("update tunnel {}", declared.key)))?;
        Ok(())
    }
}

/// The configuration of one tunnel, which Cloudflare holds as a whole: its ingress rules are
/// replaced together.
struct Configuration;

impl Resource for Configuration {
    const NAME: &'static str = "tunnel_configuration";
    type Key = String;
    type Declared = Named<String, types::CloudflareTunnelConfigurationPutConfigurationBody>;
    type Observed = Named<String, types::TunnelConfiguration>;

    fn declared_key(declared: &Self::Declared) -> String {
        declared.key.clone()
    }

    fn observed_key(observed: &Self::Observed) -> String {
        observed.key.clone()
    }
}

/// The objects of one tunnel.
struct InTunnel<'a> {
    /// The authorised client.
    client: &'a Client,
    /// The id of the account that holds the tunnel.
    account: &'a str,
    /// The tunnel's id.
    id: Uuid,
    /// The tunnel's name.
    name: &'a str,
}

impl InTunnel<'_> {
    /// Replaces the tunnel's configuration with `declared`.
    async fn put(&self, declared: &<Configuration as Resource>::Declared) -> Result<()> {
        self.client
            .cloudflare_tunnel_configuration_put_configuration()
            .account_id(self.account)
            .tunnel_id(self.id)
            .body(declared.model.clone())
            .send()
            .await
            .map_err(refused(format!(
                "put the configuration of tunnel {}",
                self.name
            )))?;
        Ok(())
    }
}

impl Api<Configuration> for InTunnel<'_> {
    async fn list(&self) -> Result<Vec<<Configuration as Resource>::Observed>> {
        Ok(self
            .client
            .cloudflare_tunnel_configuration_get_configuration()
            .account_id(self.account)
            .tunnel_id(self.id)
            .send()
            .await
            .map_err(refused(format!(
                "get the configuration of tunnel {}",
                self.name
            )))?
            .into_inner()
            .result
            .map(|model| Named::new(self.name.to_owned(), model))
            .into_iter()
            .collect())
    }

    async fn create(&self, declared: &<Configuration as Resource>::Declared) -> Result<()> {
        self.put(declared).await
    }

    async fn update(
        &self,
        _observed: &<Configuration as Resource>::Observed,
        declared: &<Configuration as Resource>::Declared,
    ) -> Result<()> {
        self.put(declared).await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use secrecy::SecretSlice;
    use serde_json::json;

    use super::configuration;
    use crate::Tunnel;

    #[test]
    fn a_configuration_routes_each_hostname_to_the_service_and_answers_the_rest_with_404() {
        let tunnel = Tunnel {
            name: "server".to_owned(),
            secret: SecretSlice::from(vec![0; 32]),
            service: "http://127.0.0.1:8080".to_owned(),
            hostnames: BTreeSet::from(["b.example.dev".to_owned(), "a.example.dev".to_owned()]),
        };
        assert_eq!(
            serde_json::to_value(configuration(&tunnel)).unwrap(),
            json!({"config": {"ingress": [
                {"hostname": "a.example.dev", "service": "http://127.0.0.1:8080"},
                {"hostname": "b.example.dev", "service": "http://127.0.0.1:8080"},
                {"service": "http_status:404"},
            ]}})
        );
    }
}
