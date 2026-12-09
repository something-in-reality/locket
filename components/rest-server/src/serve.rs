//! restic's REST backend over HTTP/1.1, API v1 and v2: the surface restic and rustic use, and
//! nothing else.
//!
//! A path's first segment names a repository, and the backend serves one: its host's, at the
//! host's name. A file of it is `config`, or a name of a [`Type`]; each is the object
//! `<host>/<file>` of the container `locket:backup@1` ([`File::object`]).
//!
//! | Request | Answer |
//! |---|---|
//! | `POST /<host>?create=true` | 200: the repository is its objects, and has nothing to make |
//! | `DELETE /<host>` | 501 |
//! | `GET /<host>/<type>/` | Each file of the type, in the [`Version`] its `Accept` chooses |
//! | `HEAD /<host>/<file>` | 200 with the file's length, or 404 |
//! | `GET /<host>/<file>` | The file, or the bytes its `Range` names ([`Span`]), as [`FILE`]; or 404 |
//! | `POST /<host>/<file>` | Writes the file, streamed |
//! | `DELETE /<host>/<file>` | Removes the file, or 404 |
//! | Any of these of another repository | 403 |
//! | Anything else | 404 |
//!
//! A request the log or the container cannot answer now is answered 503, which restic sends
//! again; one they refuse, 500.

use std::convert::Infallible;
use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::LocalBoxStream;
use http::header::{ACCEPT, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use http::{HeaderName, HeaderValue, Method, Response, StatusCode, Uri};
use http_body_util::{BodyExt as _, Either, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use locket::schema::blob::BACKUP;
use locket::schema::{Error, Name, Result};
use locket::tcp::Tcp;
use locket::{Container, Reader};
use serde::Serialize;

/// The media type of a file's bytes.
pub const FILE: &str = "binary/octet-stream";

/// The version of the API a list is answered in, as the request's `Accept` chooses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// API v1: the files' names.
    V1,
    /// API v2: the files' names and sizes.
    V2,
}

impl Version {
    /// Returns the version `accept`, the value of an `Accept` header, chooses: v2 where it names
    /// v2's media type, and v1 otherwise.
    pub fn of(accept: Option<&str>) -> Version {
        let named = |media: &str| media.split(';').next().unwrap_or_default().trim() == V2_MEDIA;
        if accept.unwrap_or_default().split(',').any(named) {
            Version::V2
        } else {
            Version::V1
        }
    }

    /// Returns its media type, which a list's `Content-Type` states.
    pub fn media(self) -> &'static str {
        match self {
            Version::V1 => "application/vnd.x.restic.rest.v1",
            Version::V2 => V2_MEDIA,
        }
    }
}

/// API v2's media type.
const V2_MEDIA: &str = "application/vnd.x.restic.rest.v2";

/// A type of a repository's files, as a path names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Type {
    /// `data`: packs of blobs.
    Data,
    /// `keys`: the keys the repository's master key is encrypted under.
    Keys,
    /// `locks`: the locks of the processes that use the repository.
    Locks,
    /// `snapshots`: snapshots.
    Snapshots,
    /// `index`: indexes of the packs.
    Index,
}

impl Type {
    /// Returns the prefix of the objects of this type of `host`'s repository: `<host>/<type>/`.
    pub fn prefix(self, host: &Name) -> String {
        format!("{host}/{self}/")
    }
}

impl fmt::Display for Type {
    /// Writes the type as a path names it: `data`, `keys`, `locks`, `snapshots`, `index`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Type::Data => "data",
            Type::Keys => "keys",
            Type::Locks => "locks",
            Type::Snapshots => "snapshots",
            Type::Index => "index",
        })
    }
}

impl FromStr for Type {
    type Err = Error;

    /// Parses the type as [`Display`](fmt::Display) writes it.
    fn from_str(s: &str) -> Result<Type> {
        Ok(match s {
            "data" => Type::Data,
            "keys" => Type::Keys,
            "locks" => Type::Locks,
            "snapshots" => Type::Snapshots,
            "index" => Type::Index,
            _ => return Err(Error::Reject(format!("unknown type `{s}`"))),
        })
    }
}

/// A file of a repository: its config, or a file of a type, by its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum File {
    /// `config`.
    Config,
    /// `<type>/<name>`.
    Named(Type, String),
}

impl File {
    /// Returns the object that holds the file of `host`'s repository: `<host>/config`, or
    /// `<host>/<type>/<name>`.
    pub fn object(&self, host: &Name) -> String {
        match self {
            File::Config => format!("{host}/config"),
            File::Named(kind, name) => format!("{}{name}", kind.prefix(host)),
        }
    }
}

/// What a request asks of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    /// `POST /<repository>?create=true`.
    Create,
    /// `DELETE /<repository>`: the whole repository.
    Destroy,
    /// `GET /<repository>/<type>/`.
    List(Type),
    /// `HEAD /<repository>/<file>`.
    Head(File),
    /// `GET /<repository>/<file>`.
    Get(File),
    /// `POST /<repository>/<file>`.
    Save(File),
    /// `DELETE /<repository>/<file>`.
    Delete(File),
}

/// A request of the backend: the repository its path names, and what it asks of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request<'a> {
    /// The path's first segment.
    pub repository: &'a str,
    /// What it asks.
    pub operation: Operation,
}

impl<'a> Request<'a> {
    /// Returns what `method` of `uri` asks; `None` where it asks nothing the backend serves.
    pub fn of(method: &Method, uri: &'a Uri) -> Option<Request<'a>> {
        let named = |name: &&str| !name.is_empty() && !name.contains('/');
        let path = uri.path().strip_prefix('/')?;
        let (repository, rest) = path.split_once('/').unwrap_or((path, ""));
        let repository = Some(repository).filter(named)?;
        let file = || -> Option<File> {
            match rest.split_once('/') {
                None if rest == "config" => Some(File::Config),
                Some((kind, name)) if named(&name) => {
                    Some(File::Named(kind.parse().ok()?, name.to_owned()))
                }
                _ => None,
            }
        };
        let listed = || -> Option<Type> { rest.strip_suffix('/').filter(named)?.parse().ok() };
        let creates = || {
            let query = uri.query().unwrap_or_default();
            query.split('&').any(|pair| pair == "create=true")
        };
        let operation = match *method {
            Method::POST if rest.is_empty() => creates().then_some(Operation::Create)?,
            Method::DELETE if rest.is_empty() => Operation::Destroy,
            Method::GET if rest.ends_with('/') => Operation::List(listed()?),
            Method::HEAD => Operation::Head(file()?),
            Method::GET => Operation::Get(file()?),
            Method::POST => Operation::Save(file()?),
            Method::DELETE => Operation::Delete(file()?),
            _ => return None,
        };
        Some(Request {
            repository,
            operation,
        })
    }
}

/// The bytes of a file a `GET` answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Span {
    /// Every byte: no `Range` is asked, or one that is not one range of bytes.
    Whole,
    /// The bytes of the range, inclusive, cut at the file's end.
    Part(RangeInclusive<u64>),
    /// None: the range starts at or past the file's end.
    Unsatisfiable,
}

impl Span {
    /// Returns the bytes `range`, the value of a `Range` header, asks of a file of `size` bytes:
    /// `bytes=<first>-<last>`, `bytes=<first>-` or `bytes=-<suffix length>`. A value of several
    /// ranges, of another unit or that does not parse is ignored, and the file is served whole.
    pub fn of(range: Option<&str>, size: u64) -> Span {
        let asked = range
            .and_then(|range| range.strip_prefix("bytes="))
            .filter(|range| !range.contains(','))
            .and_then(|range| range.split_once('-'));
        let Some((first, last)) = asked else {
            return Span::Whole;
        };
        let end = size.saturating_sub(1);
        let (start, end) = match (first.trim().parse::<u64>(), last.trim().parse::<u64>()) {
            (Ok(first), Ok(last)) if first <= last => (first, last.min(end)),
            (Ok(first), Err(_)) if last.trim().is_empty() => (first, end),
            (Err(_), Ok(suffix)) if first.trim().is_empty() => (size.saturating_sub(suffix), end),
            _ => return Span::Whole,
        };
        if start >= size {
            Span::Unsatisfiable
        } else {
            Span::Part(start..=end)
        }
    }
}

/// Returns the names of the files of the objects `objects` whose names begin with `prefix`, a
/// [`Type::prefix`], in order.
pub fn files(prefix: &str, objects: &[String]) -> Vec<String> {
    let mut names: Vec<String> = objects
        .iter()
        .filter_map(|object| object.strip_prefix(prefix))
        .filter(|name| !name.is_empty() && !name.contains('/'))
        .map(str::to_owned)
        .collect();
    names.sort_unstable();
    names
}

/// A file as API v2 lists it.
#[derive(Debug, Serialize)]
struct Listed {
    name: String,
    size: u64,
}

/// The chunks of a body streamed from an object.
type Chunks = LocalBoxStream<'static, Result<Frame<Bytes>>>;

/// The body of a response: whole, or streamed from an object.
pub type Body = Either<Full<Bytes>, StreamBody<Chunks>>;

/// The repository the backend serves: its host's, from the container `locket:backup@1`.
#[derive(Debug)]
pub struct Repository {
    host: Name,
    objects: Container,
}

impl Repository {
    /// Opens the repository of `host`.
    ///
    /// # Errors
    ///
    /// Returns the error of opening the container `locket:backup@1`.
    pub async fn open(host: Name) -> Result<Repository> {
        Ok(Repository {
            host,
            objects: Container::open(&BACKUP).await?,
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
        let (parts, body) = request.into_parts();
        let Some(asked) = Request::of(&parts.method, &parts.uri) else {
            return whole(StatusCode::NOT_FOUND, None, "");
        };
        if asked.repository != self.host.as_str() {
            return whole(StatusCode::FORBIDDEN, None, "");
        }
        let header = |name: HeaderName| {
            parts
                .headers
                .get(name)
                .and_then(|value| value.to_str().ok())
        };
        let answered = match asked.operation {
            Operation::Create => Ok(whole(StatusCode::OK, None, "")),
            Operation::Destroy => Ok(whole(StatusCode::NOT_IMPLEMENTED, None, "")),
            Operation::List(kind) => self.list(kind, Version::of(header(ACCEPT))).await,
            Operation::Head(file) => self.head(&file).await,
            Operation::Get(file) => self.get(&file, header(RANGE)).await,
            Operation::Save(file) => self.save(&file, body).await,
            Operation::Delete(file) => self.delete(&file).await,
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

    /// Returns the size of the object `object`; `None` where the container holds none.
    async fn size(&self, object: &str) -> Result<Option<u64>> {
        if !self.objects.contains(object).await? {
            return Ok(None);
        }
        self.objects.size(object).await.map(Some)
    }

    /// Answers each file of `kind` as `version` lists it: its name in v1, its name and size in
    /// v2.
    async fn list(&self, kind: Type, version: Version) -> Result<Response<Body>> {
        let prefix = kind.prefix(&self.host);
        let names = files(&prefix, &self.objects.names().await?);
        let body = match version {
            Version::V1 => serde_json::to_vec(&names),
            Version::V2 => {
                let mut listed = Vec::with_capacity(names.len());
                for name in names {
                    let size = self.objects.size(&format!("{prefix}{name}")).await?;
                    listed.push(Listed { name, size });
                }
                serde_json::to_vec(&listed)
            }
        };
        let body = body.expect("names and sizes serialize as JSON");
        Ok(whole(StatusCode::OK, Some(version.media()), body))
    }

    /// Answers the length of `file`.
    async fn head(&self, file: &File) -> Result<Response<Body>> {
        let Some(size) = self.size(&file.object(&self.host)).await? else {
            return Ok(whole(StatusCode::NOT_FOUND, None, ""));
        };
        let mut response = whole(StatusCode::OK, None, "");
        set(&mut response, CONTENT_LENGTH, size.to_string());
        Ok(response)
    }

    /// Answers the bytes of `file` that `range`, a `Range` header's value, asks, streamed as the
    /// container reads them.
    async fn get(&self, file: &File, range: Option<&str>) -> Result<Response<Body>> {
        let object = file.object(&self.host);
        let Some(size) = self.size(&object).await? else {
            return Ok(whole(StatusCode::NOT_FOUND, None, ""));
        };
        Ok(match Span::of(range, size) {
            Span::Whole => streamed(StatusCode::OK, self.objects.read(&object).await?, size),
            Span::Part(bytes) => {
                let (start, end) = (*bytes.start(), *bytes.end());
                let reader = self.objects.read_range(&object, bytes).await?;
                let status = StatusCode::PARTIAL_CONTENT;
                let mut response = streamed(status, reader, end - start + 1);
                set(
                    &mut response,
                    CONTENT_RANGE,
                    format!("bytes {start}-{end}/{size}"),
                );
                response
            }
            Span::Unsatisfiable => {
                let mut response = whole(StatusCode::RANGE_NOT_SATISFIABLE, None, "");
                set(&mut response, CONTENT_RANGE, format!("bytes */{size}"));
                response
            }
        })
    }

    /// Writes `body` as `file`, chunk by chunk as it arrives; a body that ends incomplete leaves
    /// the file as it was.
    async fn save(&self, file: &File, mut body: Incoming) -> Result<Response<Body>> {
        let mut writer = self.objects.writer(&file.object(&self.host));
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|error| Error::Retry(error.to_string()))?;
            if let Ok(data) = frame.into_data() {
                writer.write(data.to_vec()).await?;
            }
        }
        writer.finish().await?;
        Ok(whole(StatusCode::OK, None, ""))
    }

    /// Removes `file`.
    async fn delete(&self, file: &File) -> Result<Response<Body>> {
        let object = file.object(&self.host);
        if !self.objects.contains(&object).await? {
            return Ok(whole(StatusCode::NOT_FOUND, None, ""));
        }
        self.objects.delete(&object).await?;
        Ok(whole(StatusCode::OK, None, ""))
    }
}

/// Returns a response of `status` whose body is `length` bytes of a file, streamed from `reader`.
fn streamed(status: StatusCode, reader: Reader, length: u64) -> Response<Body> {
    let chunks = futures::stream::unfold(Some(reader), |reader| async move {
        let mut reader = reader?;
        match reader.read().await {
            Some(chunk) => Some((Ok(Frame::data(Bytes::from(chunk))), Some(reader))),
            None => reader.finish().await.err().map(|error| (Err(error), None)),
        }
    });
    let mut response = Response::new(Either::Right(StreamBody::new(chunks.boxed_local())));
    *response.status_mut() = status;
    set(&mut response, CONTENT_TYPE, FILE.to_owned());
    set(&mut response, CONTENT_LENGTH, length.to_string());
    response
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
        set(&mut response, CONTENT_TYPE, media.to_owned());
    }
    response
}

/// Sets the header `name` of `response` to `value`.
fn set(response: &mut Response<Body>, name: HeaderName, value: String) {
    let value =
        HeaderValue::try_from(value).expect("a length, a range or a media type is visible ASCII");
    response.headers_mut().insert(name, value);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(method: Method, uri: &str) -> Option<(String, Operation)> {
        let uri: Uri = uri.parse().expect("a URI");
        let request = Request::of(&method, &uri)?;
        Some((request.repository.to_owned(), request.operation))
    }

    fn named(kind: Type, name: &str) -> File {
        File::Named(kind, name.into())
    }

    #[test]
    fn a_request_names_its_repository_and_the_creation_a_type_s_list_or_a_file() {
        let of = |operation: Operation| Some(("exeter".to_owned(), operation));
        let cases = [
            (Method::POST, "/exeter/?create=true", of(Operation::Create)),
            (Method::POST, "/exeter?create=true", of(Operation::Create)),
            (Method::DELETE, "/exeter", of(Operation::Destroy)),
            (Method::DELETE, "/exeter/", of(Operation::Destroy)),
            (
                Method::GET,
                "/exeter/data/",
                of(Operation::List(Type::Data)),
            ),
            (
                Method::GET,
                "/exeter/snapshots/",
                of(Operation::List(Type::Snapshots)),
            ),
            (
                Method::HEAD,
                "/exeter/config",
                of(Operation::Head(File::Config)),
            ),
            (
                Method::GET,
                "/exeter/config",
                of(Operation::Get(File::Config)),
            ),
            (
                Method::POST,
                "/exeter/config",
                of(Operation::Save(File::Config)),
            ),
            (
                Method::DELETE,
                "/exeter/config",
                of(Operation::Delete(File::Config)),
            ),
            (
                Method::HEAD,
                "/exeter/keys/ab",
                of(Operation::Head(named(Type::Keys, "ab"))),
            ),
            (
                Method::GET,
                "/exeter/index/ab",
                of(Operation::Get(named(Type::Index, "ab"))),
            ),
            (
                Method::POST,
                "/exeter/data/ab",
                of(Operation::Save(named(Type::Data, "ab"))),
            ),
            (
                Method::DELETE,
                "/exeter/locks/ab",
                of(Operation::Delete(named(Type::Locks, "ab"))),
            ),
        ];
        for (method, uri, operation) in cases {
            assert_eq!(asked(method.clone(), uri), operation, "{method} {uri}");
        }
    }

    #[test]
    fn anything_else_asks_nothing() {
        for (method, uri) in [
            (Method::GET, "/"),
            (Method::GET, "/exeter"),
            (Method::POST, "/exeter/"),
            (Method::POST, "/exeter/?create=false"),
            (Method::GET, "/exeter/"),
            (Method::PUT, "/exeter/config"),
            (Method::GET, "/exeter/other/ab"),
            (Method::GET, "/exeter/other/"),
            (Method::GET, "/exeter/data/a/b"),
            (Method::GET, "/exeter/data/a/"),
            (Method::GET, "/exeter/configs"),
            (Method::GET, "//config"),
            (Method::DELETE, "/exeter/data/"),
            (Method::POST, "/exeter"),
            (Method::GET, "/exeter/config/"),
        ] {
            assert_eq!(asked(method.clone(), uri), None, "{method} {uri}");
        }
    }

    #[test]
    fn a_file_is_the_object_of_its_path_below_its_host_s_name() {
        let host = Name::from_static("exeter");
        assert_eq!(File::Config.object(&host), "exeter/config");
        assert_eq!(named(Type::Data, "ab").object(&host), "exeter/data/ab");
        assert_eq!(Type::Snapshots.prefix(&host), "exeter/snapshots/");
    }

    #[test]
    fn a_type_is_written_and_parsed_as_a_path_names_it() {
        for kind in [
            Type::Data,
            Type::Keys,
            Type::Locks,
            Type::Snapshots,
            Type::Index,
        ] {
            assert_eq!(kind.to_string().parse::<Type>(), Ok(kind));
        }
        assert!(matches!("config".parse::<Type>(), Err(Error::Reject(_))));
    }

    #[test]
    fn a_list_is_v2_where_accept_names_v2_s_media_type_and_v1_otherwise() {
        for (accept, version) in [
            (Some("application/vnd.x.restic.rest.v2"), Version::V2),
            (
                Some("text/plain, application/vnd.x.restic.rest.v2;q=0.9"),
                Version::V2,
            ),
            (Some("application/vnd.x.restic.rest.v1"), Version::V1),
            (Some("*/*"), Version::V1),
            (None, Version::V1),
        ] {
            assert_eq!(Version::of(accept), version, "{accept:?}");
        }
        assert_eq!(Version::V1.media(), "application/vnd.x.restic.rest.v1");
        assert_eq!(Version::V2.media(), "application/vnd.x.restic.rest.v2");
    }

    #[test]
    fn a_range_is_inclusive_and_cut_at_the_file_s_end() {
        let of = |range: &str| Span::of(Some(range), 10);
        assert_eq!(of("bytes=2-5"), Span::Part(2..=5));
        assert_eq!(of("bytes=7-"), Span::Part(7..=9));
        assert_eq!(of("bytes=7-100"), Span::Part(7..=9));
        assert_eq!(of("bytes=-3"), Span::Part(7..=9));
        assert_eq!(of("bytes=-30"), Span::Part(0..=9));
        assert_eq!(of("bytes=9-9"), Span::Part(9..=9));
    }

    #[test]
    fn a_range_that_starts_at_or_past_the_file_s_end_is_unsatisfiable() {
        assert_eq!(Span::of(Some("bytes=10-"), 10), Span::Unsatisfiable);
        assert_eq!(Span::of(Some("bytes=12-20"), 10), Span::Unsatisfiable);
        assert_eq!(Span::of(Some("bytes=-0"), 10), Span::Unsatisfiable);
        assert_eq!(Span::of(Some("bytes=0-"), 0), Span::Unsatisfiable);
    }

    #[test]
    fn a_value_that_is_not_one_range_of_bytes_serves_the_file_whole() {
        for range in [
            None,
            Some("items=0-1"),
            Some("bytes=0-1,4-5"),
            Some("bytes=5-2"),
            Some("bytes=a-b"),
            Some("bytes=-"),
            Some("bytes=3"),
        ] {
            assert_eq!(Span::of(range, 10), Span::Whole, "{range:?}");
        }
    }

    #[test]
    fn a_list_holds_the_names_of_one_type_of_one_host_s_repository_in_order() {
        let objects = [
            "exeter/data/b",
            "exeter/data/a",
            "exeter/keys/k",
            "exeter/config",
            "exeterx/data/c",
            "bristol/data/d",
        ];
        let objects = objects.map(str::to_owned);
        let host = Name::from_static("exeter");
        assert_eq!(files(&Type::Data.prefix(&host), &objects), ["a", "b"]);
        assert!(files(&Type::Locks.prefix(&host), &objects).is_empty());
    }
}
