//! [`Error`]: why the provider did not read or change the project.

use std::io;

use aws_lc_rs::error::{KeyRejected, Unspecified};
use bytesize::ByteSize;
use http::uri::InvalidUri;
use infrastructure::{InvalidSettings, Refused};
use jiff::SignedDuration;
use locket::schema::Transient;
use locket::schema::provider::machine::Platform;
use rustls_pki_types::pem;

use crate::TOKEN;

/// Why the provider did not read or change the project. Each failure is classified as transient
/// where it is detected ([`Transient`]); a request returns it as a `locket:kernel/types` error.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The setting [`TOKEN`] is not a service account's key in the JSON format Google writes.
    #[error("setting `{}` is not a service account key", TOKEN)]
    Key(#[source] serde_json::Error),
    /// The service account's private key is not in PKCS #8 PEM.
    #[error("service account private key is not PKCS #8 PEM")]
    Pem(#[source] pem::Error),
    /// The service account's private key is not an RSA key.
    #[error("service account private key is not an RSA key")]
    Rsa(#[source] KeyRejected),
    /// The assertion could not be signed with the service account's key.
    #[error("failed to sign with the service account key")]
    Sign(#[source] Unspecified),
    /// A request to one of Google's APIs failed, or its response is an error.
    #[error("request to Google Cloud failed")]
    Http(#[from] infrastructure::http::Error),
    /// A list's URL is not a valid URL.
    #[error("invalid URL `{url}`")]
    Url {
        /// The URL.
        url: String,
        /// Why it does not parse.
        #[source]
        source: url::ParseError,
    },
    /// A long-running operation finished with errors.
    #[error("operation failed: {0}")]
    Operation(String),
    /// A long-running operation of Workload Identity Federation's API had not finished after
    /// the polls allowed for it.
    #[error("operation `{0}` did not finish in time")]
    Unfinished(String),
    /// Cloud Storage started a resumable upload without a session URL, or with one that is not a
    /// URI.
    #[error("{host} started an upload without a valid session")]
    Session {
        /// The host.
        host: String,
        /// Why the session's URL is invalid, if one was given.
        #[source]
        source: Option<InvalidUri>,
    },
    /// Cloud Storage stored only part of an upload's chunk.
    #[error("{host} stored only part of an upload chunk")]
    Partial {
        /// The host.
        host: String,
    },
    /// Resource Manager has no project with the account's name.
    #[error("project `{project}` does not exist")]
    Project {
        /// The project's id.
        project: String,
    },
    /// The project does not list a machine it was asked to create yet.
    #[error("project lists no machine `{host}` yet")]
    Unlisted {
        /// The machine's host.
        host: String,
    },
    /// A reserved address has no IP address yet.
    #[error("address `{address}` has no IP address yet")]
    Unaddressed {
        /// The address's name.
        address: String,
    },
    /// A bucket whose policy is changed does not exist yet.
    #[error("bucket `{bucket}` does not exist yet")]
    Unbucketed {
        /// The bucket's name.
        bucket: String,
    },
    /// The request that imports a boot image carries no provision: the change was planned
    /// without creating an instance, and a new plan creates it.
    #[error("the request that creates image `{image}` carries no provision")]
    Replan {
        /// The image's name.
        image: String,
    },
    /// The machine's image could not be read from the request's stream.
    #[error("failed to read the image of `{image}`")]
    Image {
        /// The name of the boot image created from it.
        image: String,
        /// Why it could not be read.
        #[source]
        source: infrastructure::image::Error,
    },
    /// The archive of a disk could not be written, or the credential could not be written on
    /// its ESP.
    #[error("failed to archive a disk")]
    Archive(#[source] io::Error),
    /// A project's or a machine's settings do not parse.
    #[error(transparent)]
    Settings(#[from] InvalidSettings),
    /// A period of a snapshot schedule is not a span, or is a span of months or years.
    #[error("expected `{name}` to be a period such as `1d`, found `{found}`")]
    Period {
        /// The period's name in the settings: `every` or `keep`.
        name: &'static str,
        /// The text found.
        found: String,
        /// Why it is not a period.
        #[source]
        source: jiff::Error,
    },
    /// A snapshot schedule's `every` is neither a whole number of hours that divides a day nor a
    /// day.
    #[error(
        "expected `every` to be a whole number of hours that divides a day, or a day, found `{0:#}`"
    )]
    Every(SignedDuration),
    /// A snapshot schedule's `keep` is not a positive whole number of days.
    #[error("expected `keep` to be a whole number of days, found `{0:#}`")]
    Keep(SignedDuration),
    /// A machine's platform is one Compute Engine does not run.
    #[error("platform `{0}` does not run on Compute Engine")]
    Platform(Platform),
    /// A machine's disk would shrink.
    #[error("cannot shrink the disk of machine `{host}` from {from} to {to}")]
    Shrink {
        /// The machine's host.
        host: String,
        /// The disk's size.
        from: ByteSize,
        /// The configured size.
        to: ByteSize,
    },
    /// The request that creates or replaces a machine carries no provision.
    #[error("the request that creates machine `{host}` carries no provision")]
    Unprovisioned {
        /// The machine's host.
        host: String,
    },
    /// The project contains a resource with a configured name that the locket does not own.
    #[error(transparent)]
    Refused(#[from] Refused),
    /// A bucket is configured, and the project's settings have no `buckets`.
    #[error("no `buckets` in the settings of project `{project}` for bucket `{bucket}`")]
    NoBuckets {
        /// The project's id.
        project: String,
        /// The bucket's name.
        bucket: String,
    },
    /// A bucket's location would change. A bucket's location is fixed when it is created.
    #[error("cannot move bucket `{bucket}` from {from} to {to}")]
    Relocate {
        /// The bucket's name in Cloud Storage.
        bucket: String,
        /// Its location.
        from: String,
        /// The configured location.
        to: String,
    },
    /// The buckets name more than one issuer of their writers' tokens.
    #[error("buckets use different issuers: `{first}` and `{other}`")]
    Issuers {
        /// The first bucket's issuer.
        first: String,
        /// Another bucket's issuer.
        other: String,
    },
    /// A writer's key is not a JWK.
    #[error("invalid JWK for a writer's key")]
    Jwk(#[source] serde_json::Error),
    /// A writer's key has no `kid`.
    #[error("missing `kid` in a writer's key")]
    Kid,
}

impl Transient for Error {
    /// Returns whether the project may answer later: a request that failed transiently, an
    /// upload whose chunk was stored only in part, a machine, address or bucket that does not
    /// exist yet, an image whose stream failed transiently, or a change to plan again.
    fn is_transient(&self) -> bool {
        match self {
            Error::Http(error) => error.is_transient(),
            Error::Partial { .. }
            | Error::Unlisted { .. }
            | Error::Unaddressed { .. }
            | Error::Unbucketed { .. }
            | Error::Replan { .. } => true,
            Error::Key(_)
            | Error::Pem(_)
            | Error::Rsa(_)
            | Error::Sign(_)
            | Error::Url { .. }
            | Error::Image { .. }
            | Error::Operation(_)
            | Error::Unfinished(_)
            | Error::Session { .. }
            | Error::Project { .. }
            | Error::Archive(_)
            | Error::Settings(_)
            | Error::Period { .. }
            | Error::Every(_)
            | Error::Keep(_)
            | Error::Platform(_)
            | Error::Shrink { .. }
            | Error::Unprovisioned { .. }
            | Error::Refused(_)
            | Error::NoBuckets { .. }
            | Error::Relocate { .. }
            | Error::Issuers { .. }
            | Error::Jwk(_)
            | Error::Kid => false,
        }
    }
}

/// The provider's result.
pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use bytes::Bytes;
    use http::{HeaderMap, StatusCode};
    use infrastructure::http::Answer;
    use serde_json::json;

    use super::*;
    use crate::wire;

    /// Returns the error of Google's response with `status` and the reason `reason`.
    fn refused(status: StatusCode, reason: &str) -> Error {
        let body = json!({ "error": { "message": "refused", "errors": [{ "reason": reason }] } });
        let answer = Answer {
            host: "compute.googleapis.com".to_owned(),
            status,
            headers: HeaderMap::new(),
            body: Bytes::from(body.to_string()),
        };
        answer
            .success(wire::reason)
            .expect_err("a status that is not a success")
            .into()
    }

    #[test]
    fn a_rate_limit_stays_transient_through_the_crate_error() {
        let limited = refused(StatusCode::FORBIDDEN, "rateLimitExceeded");
        assert_matches!(limited, Error::Http(_));
        assert!(limited.is_transient());
        let returned = locket::schema::Error::from(limited);
        assert_matches!(returned, locket::schema::Error::Retry(_));
    }

    #[test]
    fn a_permission_denied_stays_rejected_through_the_crate_error() {
        let denied = refused(StatusCode::FORBIDDEN, "forbidden");
        assert_matches!(denied, Error::Http(_));
        let returned = locket::schema::Error::from(denied);
        assert_matches!(returned, locket::schema::Error::Reject(_));
    }
}
