//! The database as a component of this kernel reaches it, through `locket:database/read` and
//! `locket:database/write`.

use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use schema::database::{Append, Database, Id, Next, Page, Position, Put, Read, Start};
use schema::{Request, Result, TopicName};

use crate::Handle;

/// The waits between attempts of a call that may be answered later, such as one to the database:
/// without end.
pub const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

impl Handle {
    /// Makes a request about `topic`, again for as long as the database does not answer.
    async fn retried<R: Request + Clone>(
        &self,
        topic: &TopicName,
        request: R,
    ) -> Result<R::Response> {
        let call = || self.request(&request);
        let call = (call.retry(WAITS))
            .when(|error| error.is_transient() && self.running().is_ok())
            .notify(|error, _| tracing::debug!("`{topic}` is not answered: {error}"));
        call.await
    }

    async fn request<R: Request>(&self, request: &R) -> Result<R::Response> {
        let request = schema::encode(request).into();
        let response = self.call(&R::INTERFACE, R::FUNCTION, request).await?;
        Ok(schema::decode(&response.value)?)
    }
}

/// The database as the component reaches it, which writes what is appended.
impl Read for Handle {
    async fn next(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Page> {
        let next = Next {
            topic: topic.to_string(),
            key: key.map(str::to_owned),
            start,
        };
        self.retried(topic, next).await
    }
}

impl Database for Handle {
    async fn append(
        &self,
        topic: &TopicName,
        puts: Vec<Put>,
        cause: Option<Position>,
    ) -> Result<Position> {
        let number = self.randomness();
        let number = *number.first_chunk().expect("32 bytes");
        let id = Id::new(self.now(), u64::from_le_bytes(number));
        let append = Append {
            id,
            topic: topic.to_string(),
            puts,
            cause,
        };
        self.retried(topic, append).await
    }
}
