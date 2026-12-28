//! What every backend's connection has in common: one runtime, time limits and reopening.

use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use f9_contracts::{PanelError, PanelResult, TransferObserver};
use tokio::runtime::Runtime;
use tokio::sync::Mutex as AsyncMutex;

use crate::backend::NetFsConsoleLog;

/// How often a waiting transfer looks whether it was cancelled.
const CANCEL_TICK: Duration = Duration::from_millis(100);

/// The time limits of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Opening a connection, up to authentication.
    pub connect: Duration,
    /// One request and its answer.
    pub request: Duration,
    /// A transfer that neither receives nor sends anything.
    pub stall: Duration,
    /// Between the signs of life sent over an idle connection.
    pub keepalive: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(20),
            request: Duration::from_secs(30),
            stall: Duration::from_secs(60),
            keepalive: Duration::from_secs(30),
        }
    }
}

impl Timeouts {
    /// How long a check of an idle connection may take.
    pub(crate) fn probe(&self) -> Duration {
        self.request.min(Duration::from_secs(10))
    }
}

/// The runtime every connection lives on, so that keepalives are sent between requests.
pub(crate) fn runtime() -> PanelResult<&'static Runtime> {
    static RUNTIME: OnceLock<Option<Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("f9-netfs")
                .enable_all()
                .build()
                .ok()
        })
        .as_ref()
        .ok_or_else(|| PanelError::Io("cannot start the network runtime".to_owned()))
}

/// Waits for `future` on the network runtime. Not to be called from that runtime.
pub(crate) fn block_on<T>(future: impl Future<Output = PanelResult<T>>) -> PanelResult<T> {
    runtime()?.block_on(future)
}

/// Why an operation on a connection did not succeed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The connection is gone or no longer answers.
    Lost(String),
    /// The server or this computer said no; the connection still works.
    Refused(PanelError),
}

impl From<PanelError> for Failure {
    fn from(error: PanelError) -> Self {
        Self::Refused(error)
    }
}

impl From<Failure> for PanelError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Lost(why) => Self::Io(why),
            Failure::Refused(error) => error,
        }
    }
}

fn timed_out(what: &str, limit: Duration) -> Failure {
    Failure::Lost(format!(
        "{what} timed out after {} s without an answer",
        limit.as_secs_f32()
    ))
}

/// Gives `future` at most `limit`.
pub(crate) async fn within<T>(
    limit: Duration,
    what: &str,
    future: impl Future<Output = T>,
) -> Result<T, Failure> {
    tokio::time::timeout(limit, future)
        .await
        .map_err(|_| timed_out(what, limit))
}

/// Waits for one step of a transfer, which fails when nothing happens for `stall` or when
/// `observer` cancels it.
pub(crate) async fn step<T>(
    stall: Duration,
    observer: Option<&dyn TransferObserver>,
    what: &str,
    future: impl Future<Output = T>,
) -> Result<T, Failure> {
    let mut future = pin!(future);
    let start = Instant::now();
    loop {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(Failure::Refused(PanelError::Cancelled));
        }
        if let Ok(value) = tokio::time::timeout(CANCEL_TICK.min(stall), &mut future).await {
            return Ok(value);
        }
        if start.elapsed() >= stall {
            return Err(timed_out(what, stall));
        }
    }
}

/// Counts what a transfer has reported, so that a repeated one does not report it again.
pub(crate) struct Progress<'a> {
    observer: Option<&'a dyn TransferObserver>,
    reported: std::cell::Cell<u64>,
}

impl<'a> Progress<'a> {
    pub(crate) fn new(observer: Option<&'a dyn TransferObserver>) -> Self {
        Self {
            observer,
            reported: std::cell::Cell::new(0),
        }
    }

    pub(crate) const fn observer(&self) -> Option<&'a dyn TransferObserver> {
        self.observer
    }

    /// `total` bytes of the file have been transferred.
    pub(crate) fn reached(&self, total: u64) {
        let delta = total.saturating_sub(self.reported.get());
        if delta > 0 {
            self.reported.set(total);
            if let Some(observer) = self.observer {
                observer.on_bytes_transferred(delta);
            }
        }
    }
}

/// How one protocol opens a connection and checks it.
pub(crate) trait Connect: Send + Sync {
    type Connection: Send + Sync;

    async fn open(&self) -> PanelResult<Self::Connection>;

    /// Whether an open connection still answers.
    async fn answers(&self, connection: &Self::Connection) -> bool;

    /// Whether a connection can take another operation.
    fn usable(&self, _connection: &Self::Connection) -> bool {
        true
    }
}

/// A connection that is opened again after it is lost.
pub(crate) struct Link<C: Connect> {
    pub(crate) connector: C,
    current: AsyncMutex<Option<Arc<C::Connection>>>,
    console: Arc<NetFsConsoleLog>,
}

impl<C: Connect> Link<C> {
    pub(crate) fn new(connector: C, first: C::Connection, console: Arc<NetFsConsoleLog>) -> Self {
        Self {
            connector,
            current: AsyncMutex::new(Some(Arc::new(first))),
            console,
        }
    }

    async fn connection(&self) -> PanelResult<Arc<C::Connection>> {
        let mut current = self.current.lock().await;
        if let Some(connection) = current.as_ref()
            && self.connector.usable(connection)
        {
            return Ok(Arc::clone(connection));
        }
        self.console.push("Reconnecting");
        let connection = Arc::new(self.connector.open().await?);
        *current = Some(Arc::clone(&connection));
        Ok(connection)
    }

    async fn discard(&self, lost: &Arc<C::Connection>, why: &str) {
        self.console.push(format!("Connection lost: {why}"));
        let mut current = self.current.lock().await;
        if current
            .as_ref()
            .is_some_and(|connection| Arc::ptr_eq(connection, lost))
        {
            *current = None;
        }
    }

    /// Runs `operation`, which changes nothing on the server. When the connection is lost it is
    /// opened again and the operation is run once more.
    pub(crate) async fn repeatable<T>(
        &self,
        operation: impl AsyncFn(&C::Connection) -> Result<T, Failure>,
    ) -> PanelResult<T> {
        let mut repeated = false;
        loop {
            let connection = self.connection().await?;
            match operation(&connection).await {
                Ok(value) => return Ok(value),
                Err(Failure::Refused(error)) => return Err(error),
                Err(Failure::Lost(why)) => {
                    self.discard(&connection, &why).await;
                    if repeated {
                        return Err(PanelError::Io(why));
                    }
                    repeated = true;
                }
            }
        }
    }

    /// Runs `operation`, which changes the server, at most once. A connection that no longer
    /// answers is opened again first.
    pub(crate) async fn once<T>(
        &self,
        operation: impl AsyncFnOnce(&C::Connection) -> Result<T, Failure>,
    ) -> PanelResult<T> {
        let mut connection = self.connection().await?;
        if !self.connector.answers(&connection).await {
            self.discard(&connection, "it no longer answers").await;
            connection = self.connection().await?;
        }
        match operation(&connection).await {
            Ok(value) => Ok(value),
            Err(Failure::Refused(error)) => Err(error),
            Err(Failure::Lost(why)) => {
                self.discard(&connection, &why).await;
                Err(PanelError::Io(format!(
                    "{why}. The connection was lost, so this may be incomplete on the server; \
                     it was not repeated."
                )))
            }
        }
    }
}

impl<C: Connect> Drop for Link<C> {
    fn drop(&mut self) {
        // Closing a connection can start tasks.
        if let Ok(runtime) = runtime() {
            let _guard = runtime.enter();
            *self.current.get_mut() = None;
        }
    }
}
