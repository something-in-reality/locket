//! `locket-token <name> <subject> <audience> <path>`: writes the subject token of a file-sourced
//! Google Cloud credential, by which a service writes the bucket `<name>` its host requires.
//!
//! It signs a token of `subject` for `audience` with the P-256 key of the unit's credential
//! `<name>`, read from `$CREDENTIALS_DIRECTORY`, and replaces the file at `path` with it, readable
//! by its owner alone. Google's STS exchanges the token the file holds for an access token, and
//! reads the file again at each exchange.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use p256::ecdsa::SigningKey;
use p256::pkcs8::DecodePrivateKey as _;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [name, subject, audience, path] = arguments.as_slice() else {
        eprintln!("usage: locket-token <name> <subject> <audience> <path>");
        return ExitCode::from(2);
    };
    let written = signing(name).and_then(|key| {
        let token = accounts::google_cloud::token(&key, subject, audience, jiff::Timestamp::now());
        write(Path::new(path), &token)
            .map_err(|error| format!("failed to write token `{path}`: {error}"))
    });
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Returns the signing key of the unit's credential `name`, or why it fails to read.
fn signing(name: &str) -> Result<SigningKey, String> {
    let directory = std::env::var_os("CREDENTIALS_DIRECTORY")
        .ok_or_else(|| String::from("no credentials directory"))?;
    let path = PathBuf::from(directory).join(name);
    let pem = std::fs::read_to_string(&path)
        .map_err(|error| format!("failed to read key `{}`: {error}", path.display()))?;
    let secret = p256::SecretKey::from_pkcs8_pem(&pem)
        .map_err(|error| format!("invalid P-256 key `{}`: {error}", path.display()))?;
    Ok(SigningKey::from(secret))
}

/// Replaces the file at `path` with `token`, mode 0400, by a rename, so a reader finds the
/// previous token or this one whole.
fn write(path: &Path, token: &str) -> std::io::Result<()> {
    let mut staged = path.as_os_str().to_owned();
    staged.push(".new");
    let staged = PathBuf::from(staged);
    // An error is a staged file absent, which the write creates.
    let _ = std::fs::remove_file(&staged);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(&staged)?;
    file.write_all(token.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&staged, path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    // A write replaces the token the file held, readable by its owner alone.
    #[test]
    fn a_write_replaces_the_token_readable_by_its_owner() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("backup");
        write(&path, "first").expect("the first write");
        write(&path, "second").expect("the second write");
        assert_eq!(std::fs::read_to_string(&path).expect("the token"), "second");
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o400);
        let entries = std::fs::read_dir(directory.path())
            .expect("the directory")
            .count();
        assert_eq!(entries, 1);
    }
}
