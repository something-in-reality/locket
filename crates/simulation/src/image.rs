//! The published image of a platform: where [`published`] says it is, and what the internet serves
//! there, a redirect to the file, as GitHub serves a release's.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use aws_lc_rs::digest::{SHA256, digest};
use bytes::Bytes;
use http::{StatusCode, header};
use schema::declaration::Digest;
use schema::declaration::Platform;

/// The host of a release's files, and the one that it redirects to.
pub(crate) const RELEASES: [&str; 2] = ["github.com", "release-assets.githubusercontent.com"];

/// The image, a zstd frame of a raw GPT disk, one for every platform.
static IMAGE: LazyLock<Bytes> =
    LazyLock::new(|| crate::vendors::frame(&crate::vendors::disk()).into());

/// Returns the published image of each Linux platform, as nix prints them.
///
/// # Panics
///
/// Never panics: a SHA-256 digest has 32 bytes.
#[must_use]
pub fn published() -> BTreeMap<Platform, manifest::Image> {
    let hash = digest(&SHA256, &IMAGE).as_ref().try_into();
    let hash = Digest(hash.expect("a SHA-256 digest of 32 bytes"));
    [Platform::Aarch64Linux, Platform::X8664Linux]
        .into_iter()
        .map(|platform| {
            let url = format!(
                "https://{}/example/locket/releases/download/image/base-{platform}.raw.zst",
                RELEASES[0]
            );
            (platform, manifest::Image { url, hash })
        })
        .collect()
}

/// Returns what the host of `request`, one of [`RELEASES`], answers.
pub(crate) fn answer(request: &http::Request<Bytes>) -> http::Response<Bytes> {
    let path = request.uri().path();
    let mut response = http::Response::new(Bytes::new());
    if !path.ends_with(".raw.zst") {
        *response.status_mut() = StatusCode::NOT_FOUND;
    } else if request.uri().host() == Some(RELEASES[0]) {
        *response.status_mut() = StatusCode::FOUND;
        let to = format!("https://{}{path}?signature=x", RELEASES[1]);
        let to = to.parse().expect("a URL is a header's value");
        response.headers_mut().insert(header::LOCATION, to);
    } else {
        *response.body_mut() = IMAGE.clone();
    }
    response
}
