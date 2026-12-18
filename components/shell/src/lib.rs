//! `shell`: the remote shell, one OpenSSH `sshd -i` per session over the locket's own connections.
//!
//! The command opens a session through `locket:shell/shell`'s `open`, whose stream carries the
//! session's bytes: sshd's standard input, and its standard output in the stream answered. sshd
//! listens on no port.
//!
//! The component's run writes sshd's files into its directory, `/state`, which sshd reads at the
//! path on the host that the kernel gives as the setting `state`:
//!
//! - the host key, the P-256 key that `locket:kernel/identity` derives for `ssh-host`, in PKCS #8;
//! - `authorized_keys`, the operator's key, which is the locket's id, for every user;
//! - `sshd_config`, which admits each user, and root, by that key alone, and opens each session
//!   through PAM where sshd has it.
//!
//! sshd reads a user's authorized keys as the user, so the run lets every user search the
//! directory and read that file, and keeps the host key readable by its owner alone, through
//! `chmod`.

use std::sync::atomic::{AtomicBool, Ordering};

use bindings::exports::locket::shell::shell::Guest as Shell;
use bindings::exports::wasi::cli::run::Guest as Run;
use locket::identity::{self, Purpose};
use locket::proc::{self, Command};
use locket::schema::identity::{Id, Locket};
use locket::schema::{Error, Result, setting};
use locket::types::Error as Refusal;
use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use ssh_key::PublicKey;
use ssh_key::public::Ed25519PublicKey;
use wit_bindgen::{FutureReader, StreamReader};

/// The file of the host key in the directory.
const KEY: &str = "ssh_host_ecdsa_key";

/// The file of the authorized key in the directory.
const AUTHORIZED_KEYS: &str = "authorized_keys";

/// The file of sshd's configuration in the directory.
const CONFIG: &str = "sshd_config";

/// The directory of the component, as the component sees it.
const DIRECTORY: &str = "/state";

/// Whether the run has written sshd's files.
static WRITTEN: AtomicBool = AtomicBool::new(false);

/// The component.
struct Component;

impl Run for Component {
    /// Writes sshd's files, and returns an error if it cannot.
    async fn run() -> std::result::Result<(), ()> {
        match write().await {
            Ok(()) => {
                WRITTEN.store(true, Ordering::SeqCst);
                Ok(())
            }
            Err(error) => {
                eprintln!("failed to write sshd's files: {error}");
                Err(())
            }
        }
    }
}

impl Shell for Component {
    async fn open(
        input: StreamReader<u8>,
    ) -> std::result::Result<
        (
            StreamReader<u8>,
            FutureReader<std::result::Result<(), Refusal>>,
        ),
        Refusal,
    > {
        open(input).await
    }
}

/// Writes sshd's files into the directory, the host key readable by its owner alone, and lets
/// every user search the directory and read the authorized key. The directory is closed to other
/// users while the files are written, since a file is created readable by every user.
async fn write() -> Result<()> {
    let key = host_key(&identity::derive(Purpose::SshHost).await?)?;
    let locket: String = locket::setting(setting::LOCKET_ID)?;
    let directory: String = locket::setting(setting::STATE)?;
    let authorized = authorized_keys(&locket)?;
    let config = sshd_config(&directory);
    let path = |file: &str| format!("{directory}/{file}");
    chmod("0700", [directory.clone()]).await?;
    for (file, content) in [(KEY, key), (AUTHORIZED_KEYS, authorized), (CONFIG, config)] {
        locket::filesystem::write(DIRECTORY, file, content.as_bytes()).await?;
    }
    chmod("0600", [path(KEY)]).await?;
    chmod("0644", [path(AUTHORIZED_KEYS), path(CONFIG)]).await?;
    chmod("0755", [directory]).await
}

/// Returns sshd's host key, the P-256 key whose secret scalar is `scalar`, as PKCS #8 in PEM.
///
/// # Errors
///
/// Returns [`Error::Reject`] if `scalar` is not a scalar of the curve.
///
/// # Panics
///
/// Never panics: a P-256 key encodes as PKCS #8.
fn host_key(scalar: &[u8]) -> Result<String> {
    let key = p256::SecretKey::from_slice(scalar)
        .map_err(|_| Error::Reject("the derived host key is not a P-256 key".into()))?;
    let pem = key
        .to_pkcs8_pem(LineEnding::LF)
        .expect("a P-256 key encodes as PKCS #8");
    Ok(pem.to_string())
}

/// Sets the mode of each of `paths` on the host to `mode`.
///
/// # Errors
///
/// Returns the errors of `locket:kernel/proc` if `chmod` does not start, and [`Error::Retry`] if it
/// fails.
async fn chmod(mode: &str, paths: impl IntoIterator<Item = String>) -> Result<()> {
    let arguments = std::iter::once(mode.to_owned()).chain(paths);
    let process = locket::Process::start(Command::new("chmod", arguments)).await?;
    process
        .output()
        .await
        .map(drop)
        .map_err(|exited| Error::Retry(exited.to_string()))
}

/// Opens a session: one `sshd -i` whose standard input is `input`. Returns its standard output,
/// and how sshd ended, an error where it exits other than 0.
///
/// # Errors
///
/// Returns [`Error::Retry`] before the run has written sshd's files, and the errors of
/// `locket:kernel/proc` if sshd does not start.
async fn open(
    input: StreamReader<u8>,
) -> Result<(
    StreamReader<u8>,
    FutureReader<std::result::Result<(), Refusal>>,
)> {
    if !WRITTEN.load(Ordering::SeqCst) {
        return Err(Error::Retry("the shell is starting".into()));
    }
    let directory: String = locket::setting(setting::STATE)?;
    let config = format!("{directory}/{CONFIG}");
    let arguments = ["-i", "-e", "-f", &config].map(str::to_owned);
    let (output, errors, status) = proc::run(Command::new("sshd", arguments), input).await?;
    let (end, ended) = bindings::wit_future::new(|| Ok(()));
    wit_bindgen::spawn_local(async move {
        let errors = errors.collect().await;
        let status = status.await;
        let exited = (!status.success()).then(|| {
            let errors = String::from_utf8_lossy(&errors);
            let last = errors.lines().last().unwrap_or_default();
            Refusal::Reject(format!("sshd {status}: {last}"))
        });
        drop(end.write(exited.map_or(Ok(()), Err)).await);
    });
    Ok((output, ended))
}

/// Returns the `authorized_keys` of the locket whose id is `locket`: the locket's key, an ed25519
/// key, for every user.
///
/// # Errors
///
/// Returns [`Error::Reject`] if `locket` is not an id.
///
/// # Panics
///
/// Never panics: an ed25519 key has an OpenSSH encoding.
pub fn authorized_keys(locket: &str) -> Result<String> {
    let id: Id<Locket> = locket.trim().parse()?;
    let key = PublicKey::from(Ed25519PublicKey(*id.as_bytes()));
    let line = key
        .to_openssh()
        .expect("an ed25519 key has an OpenSSH encoding");
    Ok(format!("{line}\n"))
}

/// Returns the `sshd_config` of sshd's files in `directory`, the directory's path on the host.
/// Paths are quoted because they may contain spaces.
pub fn sshd_config(directory: &str) -> String {
    let lines = [
        format!("HostKey \"{directory}/{KEY}\""),
        format!("AuthorizedKeysFile \"{directory}/{AUTHORIZED_KEYS}\""),
        "AuthenticationMethods publickey".to_owned(),
        "PasswordAuthentication no".to_owned(),
        "KbdInteractiveAuthentication no".to_owned(),
        "PermitRootLogin prohibit-password".to_owned(),
        "Subsystem sftp internal-sftp".to_owned(),
        "AcceptEnv COLORTERM".to_owned(),
        "PrintMotd no".to_owned(),
        "PrintLastLog no".to_owned(),
        "UsePAM yes".to_owned(),
    ];
    lines.iter().map(|line| format!("{line}\n")).collect()
}

/// The wit-bindgen bindings for the world in `world.wit`, and the exports of [`Component`].
#[expect(
    unsafe_code,
    reason = "wit-bindgen generates the canonical ABI's unsafe glue"
)]
mod bindings {
    use super::Component;

    wit_bindgen::generate!({
        path: ["../../crates/locket/wit", "world.wit"],
        world: "locket:shell-component/shell",
        with: {
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:kernel/identity@3.0.0": ::locket::identity,
            "locket:kernel/proc@3.0.0": ::locket::proc,
            "wasi:cli/run@0.3.2": generate,
            "locket:shell/shell@1.0.0": generate,
        },
    });

    export!(Component with_types_in self);
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    // The key is RFC 8032's first public key, and the line its OpenSSH encoding, encoded by hand.
    #[test]
    fn the_operators_key_is_authorized_as_ssh_writes_an_ed25519_key() {
        let locket = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        let wire = "AAAAC3NzaC1lZDI1NTE5AAAAINdamAGCsQq31Uv+08lkBzoO4XLz2qYjJa8CGmj3B1Ea";
        assert_eq!(
            authorized_keys(locket).ok(),
            Some(format!("ssh-ed25519 {wire}\n"))
        );
    }

    #[test]
    fn text_that_is_no_locket_id_is_rejected() {
        assert_matches!(authorized_keys("00"), Err(Error::Reject(_)));
    }

    #[test]
    fn sshd_reads_its_files_from_the_directory_and_admits_by_key_alone() {
        let config = sshd_config("/var/lib/locket/shell");
        assert!(config.contains("HostKey \"/var/lib/locket/shell/ssh_host_ecdsa_key\"\n"));
        assert!(config.contains("AuthorizedKeysFile \"/var/lib/locket/shell/authorized_keys\"\n"));
        assert!(config.contains("AuthenticationMethods publickey\n"));
        assert!(config.contains("PasswordAuthentication no\n"));
    }
}
