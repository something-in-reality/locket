//! The root key, and what is encrypted with the key of the locket.

use std::{
    collections::BTreeMap,
    env,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, ensure};
use bip39::Mnemonic;
use data_encoding::HEXLOWER;
use locket_core::{Credential, Encrypted, HostName, SecretKey, Storage, derive_key};

use crate::nix::{Configuration, Nix, Secret, Source};

/// Returns the words of the root key, and makes one if there is none.
pub(crate) fn root() -> Result<Mnemonic> {
    let (file, words) = read()?;
    if let Some(words) = words {
        return Ok(words);
    }
    let words = Mnemonic::from_entropy(&rand::random::<[u8; 32]>())?;
    fs::create_dir_all(file.parent().context("the file has no directory")?)?;
    let mut created = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file)?;
    writeln!(created, "{words}")?;
    eprintln!("made the root key `{}`: keep a copy of its 24 words", file.display());
    Ok(words)
}

/// Returns the key of the locket.
pub(crate) fn locket() -> Result<SecretKey> {
    let (file, words) = read()?;
    let file = file.display();
    let words = words.with_context(|| {
        format!(
            "there is no root key: write your 24 words to `{file}`, or make one with `locket key`"
        )
    })?;
    Ok(derive_key(&SecretKey::try_from(&words.to_entropy()[..])?, "locket"))
}

/// Returns the file of the root key, and its words.
fn read() -> Result<(PathBuf, Option<Mnemonic>)> {
    let home = || Some(env::home_dir()?.join(".config"));
    let directory = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(home);
    let file = directory.context("there is no home directory: set `HOME`")?.join("locket/root.key");
    let text = match fs::read_to_string(&file) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok((file, None)),
        text => text.with_context(|| format!("`{}`", file.display()))?,
    };
    let words = Mnemonic::parse(text.split_whitespace().collect::<Vec<_>>().join(" ")).ok();
    let words = words.filter(|words| words.word_count() == 24);
    ensure!(words.is_some(), "`{}` is not a root key: write its 24 words again", file.display());
    Ok((file, words))
}

/// Decrypts a file that `locket secret seal` has written. The user knows it as `name`.
pub(crate) fn unseal(file: &Path, name: &str, locket: &SecretKey) -> Result<Vec<u8>> {
    let text = fs::read_to_string(file).with_context(|| format!("`{name}`"))?;
    let secret = text.parse::<Encrypted>().and_then(|secret| secret.decrypt(locket));
    let secret = secret.map_err(|_| {
        anyhow!("`{name}` is not encrypted for this locket: write it with `locket secret seal`")
    })?;
    Ok(secret.to_vec())
}

/// Returns the value of the secret `name` of a host.
pub(crate) fn value(
    name: &str,
    source: &Source,
    of: &Configuration,
    locket: &SecretKey,
) -> Result<Vec<u8>> {
    match source {
        Source::File(file) => unseal(file, &format!("{name}.secret"), locket),
        // r[key.derived]
        Source::Generated(number) => {
            let key = derive_key(locket, &format!("{name}/{number}")).to_bytes();
            Ok(HEXLOWER.encode(&key[..16]).into())
        }
        Source::Credential(host) => Ok(credential(host.clone(), of, locket)?.into()),
    }
}

/// Returns the value of the secret whose file is `path`, or would be if it were not generated.
pub(crate) async fn read_secret(path: &str) -> Result<Vec<u8>> {
    let locket = locket()?;
    let name = path.strip_prefix("modules/").or_else(|| path.strip_prefix("users/"));
    if let Some(name) = name.and_then(|name| name.strip_suffix(".secret"))
        && !Path::new(path).exists()
        && let nix = Nix::new()?
        && let secrets = nix.evaluate::<BTreeMap<String, Secret>>("secrets").await?
        && let Some(secret) = secrets.get(name)
    {
        return value(name, &secret.source, &nix.configuration().await?, &locket);
    }
    unseal(path.as_ref(), path, &locket)
}

/// Returns the credential of a host, as `locket host` reads it.
pub(crate) fn credential(host: HostName, of: &Configuration, locket: &SecretKey) -> Result<String> {
    ensure!(of.hosts.contains_key(&host), "there is no host `{host}`: add `hosts.{host}`");
    let log_host = &of.log.hosts[0];
    let mut storage = None;
    if host == *log_host {
        let name = "accounts/google-cloud/log.secret";
        let key = fs::exists(name)?.then(|| unseal(name.as_ref(), name, locket)).transpose()?;
        let key = key.map(String::from_utf8).transpose();
        let key = key.with_context(|| format!("`{name}` is not a text"))?;
        storage = Some(Storage { url: of.log.storage.clone(), key });
    }
    let log_host = derive_key(locket, &log_host.to_string()).public();
    let (key, locket) = (derive_key(locket, &host.to_string()), locket.public());
    Ok(serde_json::to_string(&Credential { name: host, key, locket, log_host, storage })?)
}
