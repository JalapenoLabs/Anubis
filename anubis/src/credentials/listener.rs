//! Keeping a process's values current: `LISTEN anubis_credentials`, reload on every notice.
//!
//! The listener holds one connection of its own, taken out of the pool for
//! good, because `LISTEN` belongs to a session and a pooled connection is
//! handed to somebody else between queries. It listens first and reloads
//! second, so a change that commits in between is in the reload or notified
//! after it, never neither; and it does the same after every reconnect, which
//! is what makes a dropped connection lose nothing. It holds the store only
//! weakly and stops when the last [`super::Credentials`] handle is dropped.

use std::pin::pin;
use std::sync::Weak;
use std::time::Duration;

use diesel_async::pooled_connection::deadpool::Object;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use futures_util::StreamExt;
use tokio::sync::oneshot;

use super::{CHANNEL, Credentials, Error, Inner};
use crate::db::DbPool;

/// How long the listening connection may sit silent before it is asked to answer.
///
/// A connection a network device dropped without telling either end looks
/// exactly like a quiet one; a query every minute is what tells them apart.
const KEEPALIVE: Duration = Duration::from_mins(1);

/// How long a query on the listening connection may take before the connection is given up.
///
/// The keepalive and a reload are each one small query. A connection a
/// network device dropped silently would otherwise keep them waiting for as
/// long as TCP takes to give up (about fifteen minutes on Linux), serving
/// stale values all the while; past this, the listener reconnects, and the
/// reconnect reloads everything.
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// The first wait before listening again after the connection failed.
const FIRST_RETRY: Duration = Duration::from_secs(1);

/// The longest wait between attempts to listen again, while Postgres is away.
const LONGEST_RETRY: Duration = Duration::from_secs(30);

/// How one listening session ended.
enum Ended {
    /// The last handle was dropped.
    Stopped,
    /// The connection failed; listen again after a wait.
    Disconnected,
}

/// A connection of the listener's own, already listening on [`CHANNEL`].
///
/// # Errors
/// Returns an [`Error`] when the pool cannot hand over a connection or
/// `LISTEN` is refused.
pub(super) async fn connect(pool: &DbPool) -> Result<AsyncPgConnection, Error> {
    let mut connection = Object::take(pool.get().await.map_err(Error::pool)?);
    diesel::sql_query(format!("LISTEN {CHANNEL}"))
        .execute(&mut connection)
        .await?;
    Ok(connection)
}

/// Listens on `connection` until the store is dropped, reconnecting whenever it fails.
///
/// `connection` is already listening and the store already loaded over it, so
/// the first session goes straight to waiting; every later one listens and
/// reloads first, which is what makes a dropped connection lose nothing.
pub(super) async fn listen(
    store: Weak<Inner>,
    pool: DbPool,
    connection: AsyncPgConnection,
    mut stop: oneshot::Receiver<()>,
) {
    let mut connection = Some(connection);
    let mut retry = FIRST_RETRY;

    loop {
        let listening = if let Some(handed) = connection.take() {
            Some(handed)
        } else {
            // A pool with nothing to hand out waits, so the wait for a
            // connection must end when the store does too.
            tokio::select! {
                _stopped = &mut stop => return,
                connection = reconnect(&store, &pool) => connection,
            }
        };
        if let Some(listening) = listening {
            // Connected: the next failure starts its waits from the shortest.
            retry = FIRST_RETRY;
            match session(&store, listening, &mut stop).await {
                Ended::Stopped => return,
                Ended::Disconnected => {}
            }
        }

        tokio::select! {
            _stopped = &mut stop => return,
            () = tokio::time::sleep(retry) => {}
        }
        retry = (retry * 2).min(LONGEST_RETRY);
    }
}

/// Listens again and reloads, answering the connection, or `None` when it cannot.
async fn reconnect(store: &Weak<Inner>, pool: &DbPool) -> Option<AsyncPgConnection> {
    let mut connection = match connect(pool).await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::warn!(
                error.message = %error,
                "the credentials store cannot listen for changes: {{error.message}}",
            );
            return None;
        }
    };
    match reload(store, &mut connection).await {
        Ok(()) => Some(connection),
        Err(_ended) => None,
    }
}

/// Waits for notices on `connection`, reloading on each, until it ends.
async fn session(
    store: &Weak<Inner>,
    mut connection: AsyncPgConnection,
    stop: &mut oneshot::Receiver<()>,
) -> Ended {
    loop {
        // The stream yields every notice the connection received, including
        // those that arrived while it was dropped for the keepalive below, so
        // building it afresh each turn loses nothing.
        let notice = {
            let mut notices = pin!(connection.notifications_stream());
            tokio::select! {
                _stopped = &mut *stop => return Ended::Stopped,
                notice = notices.next() => Some(notice),
                () = tokio::time::sleep(KEEPALIVE) => None,
            }
        };

        match notice {
            Some(Some(Ok(_notice))) => {
                if let Err(ended) = reload(store, &mut connection).await {
                    return ended;
                }
            }
            Some(Some(Err(error))) => {
                tracing::warn!(
                    error.message = %error,
                    "the credentials listener lost its connection: {{error.message}}",
                );
                return Ended::Disconnected;
            }
            Some(None) => {
                tracing::warn!("the credentials listener's connection closed");
                return Ended::Disconnected;
            }
            None => {
                let answered = tokio::time::timeout(
                    QUERY_TIMEOUT,
                    diesel::sql_query("SELECT 1").execute(&mut connection),
                )
                .await;
                if !matches!(answered, Ok(Ok(_rows))) {
                    tracing::warn!(
                        "the credentials listener's connection stopped answering its keepalive",
                    );
                    return Ended::Disconnected;
                }
            }
        }
    }
}

/// Reloads the store's values over `connection`.
///
/// Answers how the session ends instead when the store is gone, or when the
/// connection fails or does not answer in time, which the reconnect (listen,
/// then reload everything) is what recovers from. Until then the values held
/// stay the last good ones, which is better than none.
async fn reload(store: &Weak<Inner>, connection: &mut AsyncPgConnection) -> Result<(), Ended> {
    let credentials = Credentials {
        inner: store.upgrade().ok_or(Ended::Stopped)?,
    };
    match tokio::time::timeout(QUERY_TIMEOUT, credentials.reload(connection)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => {
            tracing::error!(
                error.message = %error,
                "the credentials store could not reload after a change: {{error.message}}",
            );
            Err(Ended::Disconnected)
        }
        Err(_elapsed) => {
            tracing::warn!("the credentials store's reload did not answer in time");
            Err(Ended::Disconnected)
        }
    }
}
