use std::io;
use std::path::PathBuf;

use iroh::endpoint::Connection;
use locket_core::{Digest, Entry, Event, Position, Prefix, PublicKey, Signed};
use serde::de::DeserializeOwned;
use tokio::io::AsyncRead;
use tokio::net::UnixStream;
use tokio::sync::Mutex;

use crate::wire::{self, Call, Purpose, Reader, Writer};
use crate::{Contents, Error, Log, Net};

/// The [`Log`] that a host serves.
///
/// Each function returns [`Error::Unavailable`] if the host cannot be reached.
#[derive(Debug)]
pub struct Client(Server);

#[derive(Debug)]
enum Server {
    Host {
        net: Net,
        id: PublicKey,
        /// The last connection to the host, which its streams share.
        connection: Mutex<Option<Connection>>,
    },
    Socket(PathBuf),
}

impl Client {
    pub(crate) fn host(net: Net, id: PublicKey) -> Client {
        let connection = Mutex::default();
        Client(Server::Host {
            net,
            id,
            connection,
        })
    }

    /// Returns a client of the log that `locketd` serves at the Unix socket `path`.
    #[must_use]
    pub fn socket(path: PathBuf) -> Client {
        Client(Server::Socket(path))
    }

    /// Opens a stream and calls a function of the log.
    async fn call(&self, call: Call) -> io::Result<(Reader, Writer)> {
        let (reader, mut writer): (Reader, Writer) = match &self.0 {
            Server::Host {
                net,
                id,
                connection,
            } => {
                let mut last = connection.lock().await;
                let connection = match last.take().filter(|it| it.close_reason().is_none()) {
                    Some(connection) => connection,
                    None => net.connect(*id).await?,
                };
                let (writer, reader) = last.insert(connection).open_bi().await?;
                (Box::new(reader), Box::new(writer))
            }
            Server::Socket(path) => {
                let (reader, writer) = UnixStream::connect(path).await?.into_split();
                (Box::new(reader), Box::new(writer))
            }
        };
        wire::write(&mut writer, &Purpose::Log(call)).await?;
        Ok((reader, writer))
    }
}

async fn answer<T: DeserializeOwned>(reader: &mut Reader) -> Result<T, Error> {
    wire::read::<Result<T, Error>>(reader).await?
}

impl Log for Client {
    async fn append(&self, events: Vec<Signed<Event>>) -> Result<Position, Error> {
        let (mut reader, _writer) = self.call(Call::Append(events)).await?;
        answer(&mut reader).await
    }

    async fn read(&self, prefix: &Prefix, after: Option<Position>) -> Result<Vec<Entry>, Error> {
        let (mut reader, _writer) = self.call(Call::Read(prefix.clone(), after)).await?;
        answer(&mut reader).await
    }

    async fn put_blob(
        &self,
        contents: impl AsyncRead + Send + Unpin + 'static,
    ) -> Result<Digest, Error> {
        let (mut reader, writer) = self.call(Call::PutBlob).await?;
        let written = wire::write_blob(writer, contents).await;
        // The server can reject the call before it has read the contents.
        match answer(&mut reader).await {
            Err(Error::Unavailable(_)) if let Err(error) = written => Err(error.into()),
            answer => answer,
        }
    }

    async fn get_blob(&self, digest: Digest, offset: u64) -> Result<Contents, Error> {
        let (mut reader, _writer) = self.call(Call::GetBlob(digest, offset)).await?;
        answer::<()>(&mut reader).await?;
        Ok(wire::read_blob(reader))
    }
}

/// The transfer failed.
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Error {
        Error::Unavailable(error.to_string())
    }
}
