//! Boot: the credential, resolved once, in one place. systemd imports the
//! ESP credential and hands it over in `$CREDENTIALS_DIRECTORY`; nothing
//! built-in shouts about its absence, so the loud, named failure is this
//! module's whole job.

use std::ffi::OsString;
use std::path::Path;

use anyhow::{Context, Result};
use protocol::{CREDENTIAL, Credential};

/// The boot read: `$CREDENTIALS_DIRECTORY/belmont`, laid out by the unit's
/// `LoadCredentialEncrypted=` wiring (`nix/`, one directory away). Read every
/// boot — first boot is not special — and never written anywhere.
pub fn credential() -> Result<Credential> {
    read(std::env::var_os("CREDENTIALS_DIRECTORY"))
}

fn read(dir: Option<OsString>) -> Result<Credential> {
    let dir = dir.context(
        "$CREDENTIALS_DIRECTORY is unset — systemd handed this daemon no credentials; \
         the unit imports the ESP credential via LoadCredentialEncrypted= (nix/default.nix)",
    )?;
    Credential::load(&Path::new(&dir).join(CREDENTIAL))
}

#[cfg(test)]
mod tests {
    use protocol::HostRoot;

    use super::*;

    fn endpoint(n: u8) -> mesh::EndpointId {
        mesh::SecretKey::from_bytes(&[n; 32]).public()
    }

    #[test]
    fn a_daemon_outside_systemd_is_told_what_is_missing() {
        let err = format!("{:#}", read(None).unwrap_err());
        assert!(err.contains("CREDENTIALS_DIRECTORY"), "{err}");
        assert!(err.contains("LoadCredentialEncrypted"), "{err}");
    }

    #[test]
    fn the_credential_reads_under_systemds_name() {
        let dir = tempfile::tempdir().unwrap();
        let written = Credential {
            host_root: HostRoot::new([7; 32]),
            cluster: "dev".into(),
            host: "dev-3".into(),
            log: vec![endpoint(1)],
        };
        std::fs::write(dir.path().join(CREDENTIAL), written.encode().as_slice()).unwrap();
        let read = read(Some(dir.path().into())).unwrap();
        assert_eq!(read.host, "dev-3");
        assert_eq!(read.log, vec![endpoint(1)]);
    }

    /// Absence and garbage both name the path they failed on — the journal
    /// line an operator debugs a dead boot from.
    #[test]
    fn a_missing_or_mangled_credential_names_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let err = format!("{:#}", read(Some(dir.path().into())).unwrap_err());
        assert!(err.contains(CREDENTIAL), "{err}");

        std::fs::write(dir.path().join(CREDENTIAL), [0xff; 8]).unwrap();
        let err = format!("{:#}", read(Some(dir.path().into())).unwrap_err());
        assert!(err.contains(CREDENTIAL), "{err}");
    }
}
