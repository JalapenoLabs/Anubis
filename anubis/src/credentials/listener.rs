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
        let listening = match connection.take() {
            Some(connection) => Some(connection),
            // A pool with nothing to hand out waits, so the wait for a
            // connection must end when the store does too.
            None => tokio::select! {
                _stopped = &mut stop => return,
                connection = reconnect(&store, &pool) => connection,
            },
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
    reload(store, &mut connection).await?;
    Some(connection)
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
                if reload(store, &mut connection).await.is_none() {
                    return Ended::Stopped;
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
                if let Err(error) = diesel::sql_query("SELECT 1").execute(&mut connection).await {
                    tracing::warn!(
                        error.message = %error,
                        "the credentials listener's connection stopped answering: \
                         {{error.message}}",
                    );
                    return Ended::Disconnected;
                }
            }
        }
    }
}

/// Reloads the store's values over `connection`, or answers `None` once the store is gone.
///
/// A reload that fails is logged and left for the next notice or reconnect:
/// the values held stay the last good ones, which is better than none.
async fn reload(store: &Weak<Inner>, connection: &mut AsyncPgConnection) -> Option<()> {
    let credentials = Credentials {
        inner: store.upgrade()?,
    };
    if let Err(error) = credentials.reload(connection).await {
        tracing::error!(
            error.message = %error,
            "the credentials store could not reload after a change: {{error.message}}",
        );
    }
    Some(())
}
