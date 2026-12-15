//! `shell`: the remote shell, one OpenSSH `sshd -i` per session over the locket's own connections.
//!
//! The command opens a session through `locket:shell/shell`'s `open`, whose stream carries the
//! session's bytes: sshd's standard input, and its standard output in the stream answered. sshd
//! listens on no port.
//!
//! The component's run writes sshd's files into its directory, `/state`, which sshd reads at the
//! path on the host that the kernel gives as the setting `state`:
//!
//! - the host key, the setting [`HOST_KEY`] that the grant `keys` names, a P-256 key in PKCS #8;
//! - `authorized_keys`, the operator's key, which is the locket's id, for every user;
//! - `sshd_config`, which admits each user, and root, by that key alone, and opens each session
//!   through PAM where sshd has it.
//!
//! sshd reads a user's authorized keys as the user, so the run lets every user search the
//! directory and read that file, and keeps the host key readable by its owner alone, through
//! `chmod`.

use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use bindings::exports::locket::shell::shell::Guest as Shell;
use bindings::exports::wasi::cli::run::Guest as Run;
use locket::component::types::Error as Refusal;
use locket::proc::proc::{self, Command};
use locket::schema::{Error, Result, setting};
use wit_bindgen::{FutureReader, StreamReader};

/// The setting that holds the host key, as the grant `keys` names it.
pub const HOST_KEY: &str = "host-key";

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
        Ok(open(input).await?)
    }
}

/// Writes sshd's files into the directory, the host key readable by its owner alone, and lets
/// every user search the directory and read the authorized key. The directory is closed to other
/// users while the files are written, since a file is created readable by every user.
async fn write() -> Result<()> {
    let key: String = locket::setting(HOST_KEY)?;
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

/// Sets the mode of each of `paths` on the host to `mode`.
///
/// # Errors
///
/// Returns the errors of `locket:proc` if `chmod` does not start, and [`Error::Retry`] if it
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
/// `locket:proc` if sshd does not start.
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
        let exited = (status != 0).then(|| {
            let errors = String::from_utf8_lossy(&errors);
            let last = errors.lines().last().unwrap_or_default();
            Refusal::Reject(format!("sshd exited with status {status}: {last}"))
        });
        drop(end.write(exited.map_or(Ok(()), Err)).await);
    });
    Ok((output, ended))
}

/// Returns the `authorized_keys` of the locket whose id is `locket`, 64 hexadecimal digits: the
/// locket's key, an ed25519 key, for every user.
///
/// # Errors
///
/// Returns [`Error::Reject`] if `locket` is not 32 bytes in hexadecimal.
pub fn authorized_keys(locket: &str) -> Result<String> {
    let key = hex::decode(locket.trim())
        .ok()
        .filter(|key| key.len() == 32)
        .ok_or_else(|| Error::Reject(format!("invalid locket id `{locket}`")))?;
    let mut wire = Vec::new();
    for field in [b"ssh-ed25519".as_slice(), &key] {
        let length = u32::try_from(field.len()).expect("a field is short");
        wire.extend_from_slice(&length.to_be_bytes());
        wire.extend_from_slice(field);
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(wire);
    Ok(format!("ssh-ed25519 {encoded}\n"))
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
#[allow(
    unsafe_code,
    missing_docs,
    missing_debug_implementations,
    unreachable_pub,
    reason = "wit-bindgen generates the items and documents what the WIT documents"
)]
mod bindings {
    use super::Component;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:shell-component/shell",
        with: {
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:proc/proc@1.0.0": ::locket::proc::proc,
            "wasi:cli/run@0.3.2": generate,
            "locket:shell/shell@1.0.0": generate,
        },
    });

    export!(Component with_types_in self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_operators_key_is_authorized_as_ssh_writes_an_ed25519_key() {
        let locket = "00".repeat(31) + "01";
        let wire_of_ed25519_with_key_one =
            "AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAB";
        assert_eq!(
            authorized_keys(&locket).ok(),
            Some(format!("ssh-ed25519 {wire_of_ed25519_with_key_one}\n"))
        );
        assert!(authorized_keys("00").is_err());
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
