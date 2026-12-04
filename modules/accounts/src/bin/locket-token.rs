//! `locket-token <name> <subject> <audience>`: the executable of an executable-sourced Google
//! Cloud credential, by which a service writes the bucket `<name>` its host requires.
//!
//! It signs a token of `subject` for `audience` with the P-256 key of the service's credential
//! `<name>`, read from `$CREDENTIALS_DIRECTORY`, and prints it as Google's executable response,
//! version 1, which Google's STS exchanges for an access token.

use std::path::PathBuf;
use std::process::ExitCode;

use p256::pkcs8::DecodePrivateKey as _;
use serde_json::json;

/// The token type of an OIDC ID token, as an executable response names it.
const JWT: &str = "urn:ietf:params:oauth:token-type:jwt";

fn main() -> ExitCode {
    net::tls::install();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [name, subject, audience] = arguments.as_slice() else {
        eprintln!("usage: locket-token <name> <subject> <audience>");
        return ExitCode::from(2);
    };
    let now = jiff::Timestamp::now();
    let response = match signing(name) {
        Ok(key) => json!({
            "version": 1,
            "success": true,
            "token_type": JWT,
            "id_token": accounts::google_cloud::token(&key, subject, audience, now),
            "expiration_time": (now + accounts::google_cloud::LIFETIME).as_second(),
        }),
        Err(error) => json!({
            "version": 1,
            "success": false,
            "code": "UNREADABLE_KEY",
            "message": error,
        }),
    };
    println!("{response}");
    ExitCode::SUCCESS
}

/// Returns the signing key of the credential `name` of the service, or why it does not read.
fn signing(name: &str) -> Result<p256::ecdsa::SigningKey, String> {
    let directory = std::env::var_os("CREDENTIALS_DIRECTORY")
        .ok_or_else(|| String::from("no credentials directory"))?;
    let path = PathBuf::from(directory).join(name);
    let pem = std::fs::read_to_string(&path)
        .map_err(|error| format!("key `{}` does not read: {error}", path.display()))?;
    let secret = p256::SecretKey::from_pkcs8_pem(&pem)
        .map_err(|error| format!("key `{}` is no P-256 key: {error}", path.display()))?;
    Ok(p256::ecdsa::SigningKey::from(secret))
}
