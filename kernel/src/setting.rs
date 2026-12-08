//! A component's settings, as its `wasi:config/store` carries them.
//!
//! A [`Setting::Sealed`] holds, for each host the component runs on, the value sealed to that
//! host's seed ([`seal`]), bound to the component's name and the setting's. Beside its own, a
//! component reads [`locket::setting::LOCKET`], and on a host [`locket::setting::HOST`] and,
//! where it is granted `key`, [`locket::setting::KEY`]: the seed its host derives for it.

use identity::{Format as _, Host, Level, Name, Sealed, Seed};
use locket::declaration::{Component, Declaration, Setting};
use wasmtime_wasi_config::WasiConfigVariables;

use crate::inner::Keys;

/// Seals `value`, the setting `setting` of the component `component`, to the host whose seed is
/// `host`: the bytes [`Setting::Sealed`] holds for the host.
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
///
/// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
/// let sealed = kernel::setting::seal(&host, "resend", "token", "re_123");
/// assert!(!sealed.is_empty());
/// # Ok::<(), identity::Error>(())
/// ```
pub fn seal(host: &Seed<Host>, component: &str, setting: &str, value: &str) -> Vec<u8> {
    host.seal(
        &[component.as_bytes(), setting.as_bytes()],
        value.as_bytes(),
    )
    .encode()
}

/// Returns the value [`seal`] sealed to `seed`.
fn open<L: Level>(
    seed: &Seed<L>,
    component: &str,
    setting: &str,
    sealed: &[u8],
) -> identity::Result<String> {
    let sealed = Sealed::decode(sealed)?;
    let value = seed.open(&[component.as_bytes(), setting.as_bytes()], &sealed)?;
    String::from_utf8(value.to_vec()).map_err(|_| identity::Error::Open)
}

/// Returns the settings of the component `name`, as `component` states them, on the kernel of
/// `keys`.
///
/// # Errors
///
/// Returns why a sealed setting does not open.
pub(crate) fn variables(
    keys: &Keys,
    declaration: &Declaration,
    name: &str,
    component: &Component,
) -> Result<WasiConfigVariables, String> {
    let mut variables = WasiConfigVariables::new();
    for (setting, value) in &component.settings {
        let value = match value {
            Setting::Value(value) => value.clone(),
            Setting::Sealed(sealed) => opened(keys, name, setting, sealed)
                .ok_or_else(|| format!("setting `{setting}` does not open"))?,
        };
        variables.insert(setting.as_str(), value);
    }
    variables.insert(locket::setting::LOCKET, declaration.locket.as_str());
    if let Keys::Host(credential) = keys {
        variables.insert(locket::setting::HOST, credential.names().host.as_str());
        if component.grants.key {
            let label: Name = name
                .parse()
                .map_err(|error| format!("no key for `{name}`: {error}"))?;
            let key = credential.seed().component(&label).to_hex();
            variables.insert(locket::setting::KEY, key.as_str());
        }
    }
    Ok(variables)
}

/// Returns the value of a sealed setting: on a host, the one sealed to it; on an operator, which
/// derives every host's seed, the first that opens.
fn opened(
    keys: &Keys,
    component: &str,
    setting: &str,
    sealed: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Option<String> {
    match keys {
        Keys::Host(credential) => {
            let bytes = sealed.get(credential.names().host.as_str())?;
            open(credential.seed(), component, setting, bytes).ok()
        }
        Keys::Operator(locket) => sealed.iter().find_map(|(host, bytes)| {
            let host = locket.child(&host.parse().ok()?);
            open(&host, component, setting, bytes).ok()
        }),
    }
}

#[cfg(test)]
mod tests {
    use identity::Root;

    use super::*;

    fn host(name: &str) -> Seed<Host> {
        let locket = Seed::<Root>::from_hex(&"07".repeat(32)).expect("a seed");
        locket
            .child(&"test".parse().expect("a name"))
            .child(&name.parse().expect("a name"))
    }

    // A value sealed to a host opens under its seed, for its component and setting alone.
    #[test]
    fn a_sealed_setting_opens_for_its_host_component_and_name() {
        let sealed = seal(&host("one"), "resend", "token", "re_123");
        let opened = open(&host("one"), "resend", "token", &sealed).expect("it opens");
        assert_eq!(opened, "re_123");
        assert!(open(&host("two"), "resend", "token", &sealed).is_err());
        assert!(open(&host("one"), "cloudflare", "token", &sealed).is_err());
        assert!(open(&host("one"), "resend", "key", &sealed).is_err());
    }
}
