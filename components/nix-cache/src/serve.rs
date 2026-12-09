//! nix's binary cache over HTTP/1.1: the surface nix uses, and nothing else.
//!
//! | Request | Answer |
//! |---|---|
//! | `GET /nix-cache-info` | [`INFO`] |
//! | `GET /<hash>.narinfo` | The narinfo of the topic's key `<hash>`, or 404 |
//! | `PUT /<hash>.narinfo` | Publishes it ([`narinfo`]), or 400 |
//! | `HEAD /nar/<file>` | 200 where the container holds the object `<file>`, or 404 |
//! | `GET /nar/<file>` | The object, streamed, or 404 |
//! | `PUT /nar/<file>` | Writes the object, streamed |
//! | Anything else | 404 |
//!
//! A request the log or the container cannot answer now is answered 503, which nix sends again;
//! one they refuse, 500.

use std::convert::Infallible;
use std::str::Utf8Error;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::LocalBoxStream;
use http::header::CONTENT_TYPE;
use http::{Method, Response, StatusCode};
use http_body_util::{BodyExt as _, Either, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use locket::schema::nix::{NAR, Narinfo as Published};
use locket::schema::{Error, Result};
use locket::tcp::Tcp;
use locket::{Container, Topic};
use nix_store::Narinfo;

/// The body of `nix-cache-info`: the store the cache's paths belong to, and that nix may ask it
/// about many paths at once.
pub const INFO: &str = "StoreDir: /nix/store\nWantMassQuery: 1\n";

/// What a request asks of the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// `GET /nix-cache-info`.
    Info,
    /// `GET /<hash>.narinfo`.
    GetNarinfo(String),
    /// `PUT /<hash>.narinfo`.
    PutNarinfo(String),
    /// `HEAD /nar/<file>`.
    HeadNar(String),
    /// `GET /nar/<file>`.
    GetNar(String),
    /// `PUT /nar/<file>`.
    PutNar(String),
    /// Anything else.
    Other,
}

impl Request {
    /// Returns what `method` of `path` asks.
    pub fn of(method: &Method, path: &str) -> Request {
        let path = path.strip_prefix('/').unwrap_or(path);
        let named = |name: &&str| !name.is_empty() && !name.contains('/');
        let narinfo = path
            .strip_suffix(".narinfo")
            .filter(named)
            .map(str::to_owned);
        let nar = path.strip_prefix("nar/").filter(named).map(str::to_owned);
        match (method, path, narinfo, nar) {
            (&Method::GET, "nix-cache-info", _, _) => Request::Info,
            (&Method::GET, _, Some(hash), _) => Request::GetNarinfo(hash),
            (&Method::PUT, _, Some(hash), _) => Request::PutNarinfo(hash),
            (&Method::HEAD, _, _, Some(file)) => Request::HeadNar(file),
            (&Method::GET, _, _, Some(file)) => Request::GetNar(file),
            (&Method::PUT, _, _, Some(file)) => Request::PutNar(file),
            _ => Request::Other,
        }
    }
}

/// Why a narinfo put is not published.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// Its body is not text.
    #[error("narinfo is not UTF-8")]
    Text(#[source] Utf8Error),
    /// It does not parse.
    #[error("invalid narinfo")]
    Invalid(#[source] nix_store::Error),
    /// It is put at the hash part of another path than its own.
    #[error("narinfo of `{path}` put at `{hash}`")]
    Elsewhere {
        /// The hash part it is put at.
        hash: String,
        /// Its path.
        path: String,
    },
    /// The container does not hold the NAR it names.
    #[error("NAR `{0}` is not an object")]
    Unheld(String),
}

/// Returns the narinfo `body`, put at the hash part `hash`, as the event the cache publishes,
/// with what it states.
///
/// # Errors
///
/// Returns [`Refusal::Text`] or [`Refusal::Invalid`] for a body that is no narinfo, and
/// [`Refusal::Elsewhere`] for a narinfo of a path whose hash part is not `hash`.
pub fn narinfo(hash: &str, body: &[u8]) -> Result<(Published, Narinfo), Refusal> {
    let text = std::str::from_utf8(body).map_err(Refusal::Text)?;
    let narinfo: Narinfo = text.parse().map_err(Refusal::Invalid)?;
    if narinfo.path.hash_part() != hash {
        return Err(Refusal::Elsewhere {
            hash: hash.to_owned(),
            path: narinfo.path.to_string(),
        });
    }
    let published = Published {
        hash: hash.to_owned(),
        text: text.to_owned(),
    };
    Ok((published, narinfo))
}

/// The chunks of a body streamed from an object.
type Chunks = LocalBoxStream<'static, Result<Frame<Bytes>>>;

/// The body of a response: whole, or streamed from an object.
pub type Body = Either<Full<Bytes>, StreamBody<Chunks>>;

/// What the cache serves from: the topic of its narinfos and the container of its NARs.
#[derive(Debug)]
pub struct Contents {
    narinfos: Topic<Published>,
    nars: Container,
}

impl Contents {
    /// Opens the topic `locket:narinfo@1` and the container `locket:nar@1`.
    ///
    /// # Errors
    ///
    /// Returns the error of opening either.
    pub async fn open() -> Result<Contents> {
        Ok(Contents {
            narinfos: Topic::open().await?,
            nars: Container::open(&NAR).await?,
        })
    }

    /// Serves the requests of `tcp` as HTTP/1.1 until it closes.
    ///
    /// # Errors
    ///
    /// Returns hyper's error where the connection fails.
    pub async fn serve(&self, tcp: Tcp) -> hyper::Result<()> {
        let service =
            service_fn(|request| async move { Ok::<_, Infallible>(self.answer(request).await) });
        http1::Builder::new()
            .serve_connection(TokioIo::new(tcp), service)
            .await
    }

    /// Answers `request`.
    async fn answer(&self, request: http::Request<Incoming>) -> Response<Body> {
        let asked = Request::of(request.method(), request.uri().path());
        let answered = match asked {
            Request::Info => Ok(whole(StatusCode::OK, Some("text/x-nix-cache-info"), INFO)),
            Request::GetNarinfo(hash) => self.get_narinfo(&hash).await,
            Request::PutNarinfo(hash) => self.put_narinfo(&hash, request.into_body()).await,
            Request::HeadNar(file) => self.nars.contains(&file).await.map(|held| {
                let status = if held {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                };
                whole(status, None, "")
            }),
            Request::GetNar(file) => self.get_nar(&file).await,
            Request::PutNar(file) => self.put_nar(&file, request.into_body()).await,
            Request::Other => Ok(whole(StatusCode::NOT_FOUND, None, "")),
        };
        answered.unwrap_or_else(|error| {
            eprintln!("request failed: {error}");
            let status = match error {
                Error::Retry(_) => StatusCode::SERVICE_UNAVAILABLE,
                Error::Reject(_) => StatusCode::INTERNAL_SERVER_ERROR,
            };
            whole(status, None, "")
        })
    }

    /// Answers the narinfo of `hash`.
    async fn get_narinfo(&self, hash: &str) -> Result<Response<Body>> {
        Ok(match self.narinfos.get(&hash.to_owned()).await? {
            Some(narinfo) => whole(StatusCode::OK, Some("text/x-nix-narinfo"), narinfo.text),
            None => whole(StatusCode::NOT_FOUND, None, ""),
        })
    }

    /// Publishes the narinfo `body` at `hash`, where its NAR is an object.
    async fn put_narinfo(&self, hash: &str, body: Incoming) -> Result<Response<Body>> {
        let body = body
            .collect()
            .await
            .map_err(|error| Error::Retry(error.to_string()))?;
        let refused = |refusal: Refusal| {
            eprintln!("narinfo refused: {refusal}");
            Ok(whole(StatusCode::BAD_REQUEST, None, refusal.to_string()))
        };
        let (published, narinfo) = match narinfo(hash, &body.to_bytes()) {
            Ok(narinfo) => narinfo,
            Err(refusal) => return refused(refusal),
        };
        if !self.nars.contains(&narinfo.nar).await? {
            return refused(Refusal::Unheld(narinfo.nar));
        }
        self.narinfos.set(&published).await?;
        Ok(whole(StatusCode::OK, None, ""))
    }

    /// Answers the object `file`, streamed as the container reads it.
    async fn get_nar(&self, file: &str) -> Result<Response<Body>> {
        if !self.nars.contains(file).await? {
            return Ok(whole(StatusCode::NOT_FOUND, None, ""));
        }
        let reader = self.nars.read(file).await?;
        let chunks = futures::stream::unfold(Some(reader), |reader| async move {
            let mut reader = reader?;
            match reader.read().await {
                Some(chunk) => Some((Ok(Frame::data(Bytes::from(chunk))), Some(reader))),
                None => reader.finish().await.err().map(|error| (Err(error), None)),
            }
        });
        let mut response = Response::new(Either::Right(StreamBody::new(chunks.boxed_local())));
        let media = http::HeaderValue::from_static("application/x-nix-nar");
        response.headers_mut().insert(CONTENT_TYPE, media);
        Ok(response)
    }

    /// Writes `body` as the object `file`, chunk by chunk as it arrives; a body that ends
    /// incomplete leaves the object as it was.
    async fn put_nar(&self, file: &str, mut body: Incoming) -> Result<Response<Body>> {
        let mut writer = self.nars.writer(file);
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|error| Error::Retry(error.to_string()))?;
            if let Ok(data) = frame.into_data() {
                writer.write(data.to_vec()).await?;
            }
        }
        writer.finish().await?;
        Ok(whole(StatusCode::OK, None, ""))
    }
}

/// Returns a response of `status` whose body is `body`, of the media type `media` where named.
fn whole(
    status: StatusCode,
    media: Option<&'static str>,
    body: impl Into<Bytes>,
) -> Response<Body> {
    let mut response = Response::new(Either::Left(Full::new(body.into())));
    *response.status_mut() = status;
    if let Some(media) = media {
        response
            .headers_mut()
            .insert(CONTENT_TYPE, http::HeaderValue::from_static(media));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The narinfo nix 2.35 wrote for a path `b` that refers to a path `a`.
    const WRITTEN: &str = "\
StorePath: /nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-b
URL: nar/1fjdxxh8c0x81v01v7cagy5npk68fr5hl2iifmd35wsig41xrhiw.nar
Compression: none
FileHash: sha256:1fjdxxh8c0x81v01v7cagy5npk68fr5hl2iifmd35wsig41xrhiw
FileSize: 160
NarHash: sha256:1fjdxxh8c0x81v01v7cagy5npk68fr5hl2iifmd35wsig41xrhiw
NarSize: 160
References: rgvx8qcw68vk0jy581zc2ij45vd3ihbd-a
Deriver: f29gzw946973303qhxmblni5lrc8s3pr-b.drv
";

    #[test]
    fn a_request_names_the_cache_info_a_narinfo_by_hash_or_a_nar_by_file_name() {
        let of = |method: Method, path: &str| Request::of(&method, path);
        assert_eq!(of(Method::GET, "/nix-cache-info"), Request::Info);
        assert_eq!(
            of(Method::GET, "/abc.narinfo"),
            Request::GetNarinfo("abc".into())
        );
        assert_eq!(
            of(Method::PUT, "/abc.narinfo"),
            Request::PutNarinfo("abc".into())
        );
        assert_eq!(
            of(Method::HEAD, "/nar/abc.nar"),
            Request::HeadNar("abc.nar".into())
        );
        assert_eq!(
            of(Method::GET, "/nar/abc.nar"),
            Request::GetNar("abc.nar".into())
        );
        assert_eq!(
            of(Method::PUT, "/nar/abc.nar"),
            Request::PutNar("abc.nar".into())
        );
    }

    #[test]
    fn anything_else_is_other() {
        for (method, path) in [
            (Method::GET, "/"),
            (Method::HEAD, "/nix-cache-info"),
            (Method::PUT, "/nix-cache-info"),
            (Method::GET, "/.narinfo"),
            (Method::HEAD, "/abc.narinfo"),
            (Method::DELETE, "/abc.narinfo"),
            (Method::GET, "/nar/"),
            (Method::GET, "/nar/a/b"),
            (Method::GET, "/log/abc.drv"),
            (Method::GET, "/abc.ls"),
            (Method::POST, "/nar/abc.nar"),
        ] {
            assert_eq!(
                Request::of(&method, path),
                Request::Other,
                "{method} {path}"
            );
        }
    }

    #[test]
    fn a_narinfo_is_published_as_nix_sent_it_at_its_path_s_hash_part() {
        let hash = "jwq8navmnqrj8mpiy15cyrswz6h0v854";
        let (published, narinfo) = narinfo(hash, WRITTEN.as_bytes()).expect("published");
        assert_eq!(
            published,
            Published {
                hash: hash.into(),
                text: WRITTEN.into()
            }
        );
        assert_eq!(
            narinfo.nar,
            "1fjdxxh8c0x81v01v7cagy5npk68fr5hl2iifmd35wsig41xrhiw.nar"
        );
    }

    #[test]
    fn a_narinfo_that_is_no_narinfo_or_is_put_at_another_path_s_hash_part_is_refused() {
        let hash = "jwq8navmnqrj8mpiy15cyrswz6h0v854";
        assert!(matches!(
            narinfo(hash, &[0xff, 0xfe]),
            Err(Refusal::Text(_))
        ));
        assert!(matches!(
            narinfo(hash, b"StorePath: x\n"),
            Err(Refusal::Invalid(_))
        ));
        let elsewhere = narinfo("rgvx8qcw68vk0jy581zc2ij45vd3ihbd", WRITTEN.as_bytes());
        assert!(matches!(elsewhere, Err(Refusal::Elsewhere { .. })));
    }
}
