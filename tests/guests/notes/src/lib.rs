//! An app that keeps notes. Its setting `release` says which release of it runs, and its setting
//! `topic` the topic of its events.
//!
//! | Request | Response |
//! |---|---|
//! | `PUT /<note>` | Once the note is appended, its position. Its file is the note `REPEATED` times |
//! | `GET /` | The release, then a line for each note, in order: its position and its text |
//! | `GET /files` | As `GET /`, with the notes alone whose file is whole |
//! | `GET /of/<topic>` | The number of events of another topic |
//! | `GET /secret` | What its secret `token` holds, or nothing where it has none |
//! | `GET /grown` | Whether it gets as much memory again as an app has |
//!
//! A request that the database does not answer, or refuses, is answered with
//! `503 Service Unavailable` and why. The app writes a line for each note that it keeps, and once
//! it has read each file.

use bytes::Bytes;
use http::{Method, StatusCode};
use http_body_util::Full;
use locket::schema::TopicName;
use locket::schema::database::{Database as _, Put, Record, Start};
use locket::{Contents, Database, Pages};
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

/// How often a note's file repeats its text.
const REPEATED: usize = 400;

/// As much memory as an app has.
const MEMORY: usize = 64 << 20;

wasip3::http::service::export!(Notes);

struct Notes;

impl wasip3::exports::http::handler::Guest for Notes {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let path = request.uri().path().trim_start_matches('/');
        let answer = match (request.method(), path) {
            (&Method::PUT, note) => write(note).await,
            (_, "files") => show(true).await,
            (_, "secret") => secret().await,
            (_, "grown") => Ok(grows().to_string()),
            (_, path) => match path.strip_prefix("of/") {
                Some(topic) => count(topic).await,
                None => show(false).await,
            },
        };
        let (status, body) = match answer {
            Ok(body) => (StatusCode::OK, body),
            Err(error) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()),
        };
        let mut response = http::Response::new(Full::new(Bytes::from(body)));
        *response.status_mut() = status;
        http_into_wasi_response(response)
    }
}

/// Returns what the secret `token` of the app holds.
async fn secret() -> locket::Result<String> {
    let secret = locket::key::open::secret("token".to_owned()).await?;
    Ok(String::from_utf8_lossy(&secret.unwrap_or_default()).into_owned())
}

/// Returns the topic of the app's notes.
fn topic() -> locket::Result<TopicName> {
    locket::setting("topic")
}

/// Appends `note`, and returns its position.
async fn write(note: &str) -> locket::Result<String> {
    let (contents, mut writer) = Contents::writer();
    let topic = topic()?;
    let half = note.repeat(REPEATED / 2).into_bytes();
    let written = async {
        if writer.write(half.clone()).await.is_ok() && writer.write(half).await.is_ok() {
            writer.finish().await;
        }
    };
    let (stored, ()) = futures::join!(Database.store(contents), written);
    let put = Put {
        key: None,
        value: Some(note.as_bytes().to_vec()),
        file: Some(stored?),
    };
    let position = Database.append(&topic, vec![put], None).await?;
    eprintln!("kept {note}");
    Ok(u64::from(position).to_string())
}

/// Returns the release, and each note, or if `whole`, each whose file is whole.
async fn show(whole: bool) -> locket::Result<String> {
    let release: String = locket::setting("release")?;
    let mut shown = format!("release {release}\n");
    let topic = topic()?;
    let mut notes = Pages::new(Database, topic.clone(), None, Start::All);
    for Record {
        position,
        value,
        file,
        ..
    } in notes.held().await?
    {
        let note = String::from_utf8_lossy(&value.unwrap_or_default()).into_owned();
        if whole {
            let mut bytes = Vec::new();
            let take = |chunk: &[u8]| {
                bytes.extend_from_slice(chunk);
                Ok(())
            };
            if let Some(file) = file {
                Database.download(&topic, position, &file, take).await?;
            }
            if bytes != note.repeat(REPEATED).into_bytes() {
                continue;
            }
        }
        shown.push_str(&format!("{} {note}\n", u64::from(position)));
    }
    if whole {
        eprintln!("read each file");
    }
    Ok(shown)
}

fn grows() -> bool {
    let mut memory: Vec<u8> = Vec::new();
    let reserved = memory.try_reserve_exact(MEMORY);
    std::hint::black_box(memory);
    reserved.is_ok()
}

/// Returns the number of events of `topic`.
async fn count(topic: &str) -> locket::Result<String> {
    let topic: TopicName = topic.parse().map_err(locket::schema::Error::from)?;
    let mut events = Pages::new(Database, topic, None, Start::All);
    Ok(events.held().await?.len().to_string())
}
