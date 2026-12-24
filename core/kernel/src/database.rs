//! The database as a component of this kernel reaches it, through `locket:database/read` and
//! `locket:database/write`.

use std::fmt;
use std::sync::{Arc, Weak};
use std::time::{Duration, UNIX_EPOCH};

use backon::{ExponentialBuilder, Retryable as _};
use schema::database::{Append, Id, Next, Page, Position, Put, Read, Start};
use schema::{Name, Request, Result, TopicName};
use wasmtime_wasi::HostWallClock;

use crate::inner::{Imported, Inner};
use crate::refused::Refused;
use crate::state::randomness;

/// The waits between attempts of a call that may be answered later, such as one to the database:
/// without end.
pub const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The database as a component of a kernel reaches it: the component writes what is appended.
#[derive(Clone)]
pub(crate) struct Database {
    kernel: Weak<Inner>,
    component: Name,
}

impl fmt::Debug for Database {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Database")
            .field("component", &self.component)
            .finish_non_exhaustive()
    }
}

impl Database {
    pub(crate) fn new(kernel: &Arc<Inner>, component: &Name) -> Database {
        Database {
            kernel: Arc::downgrade(kernel),
            component: component.clone(),
        }
    }

    /// Makes a request about `topic`, again for as long as the database does not answer.
    async fn retried<R: Request + Clone>(
        &self,
        topic: &TopicName,
        request: R,
    ) -> Result<R::Response> {
        let call = || self.call(&request);
        let call = (call.retry(WAITS))
            .when(|error| error.is_transient() && self.runs())
            .notify(|error, _| tracing::debug!("`{topic}` is not answered: {error}"));
        call.await
    }

    async fn call<R: Request>(&self, request: &R) -> Result<R::Response> {
        let request = schema::encode(request);
        let target = Imported::new(self.kernel.clone(), self.component.clone(), R::INTERFACE);
        let response = target.call(R::FUNCTION, request.into()).await?;
        Ok(schema::decode(&response.value)?)
    }

    fn runs(&self) -> bool {
        let kernel = self.kernel.upgrade();
        kernel.is_some_and(|kernel| !kernel.is_stopped())
    }
}

impl Read for Database {
    async fn next(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Page> {
        let next = Next {
            topic: topic.to_string(),
            key: key.map(str::to_owned),
            start,
        };
        self.retried(topic, next).await
    }
}

impl schema::database::Database for Database {
    async fn append(
        &self,
        topic: &TopicName,
        puts: Vec<Put>,
        cause: Option<Position>,
    ) -> Result<Position> {
        let id = {
            let kernel = self.kernel.upgrade().ok_or(Refused::Stopped)?;
            let number = randomness(&kernel, &self.component);
            let number = *number.first_chunk().expect("32 bytes");
            let time = UNIX_EPOCH + HostWallClock::now(&kernel.clock);
            Id::new(time, u64::from_le_bytes(number))
        };
        let append = Append {
            id,
            topic: topic.to_string(),
            puts,
            cause,
        };
        self.retried(topic, append).await
    }
}
