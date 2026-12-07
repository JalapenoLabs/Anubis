//! The credentials store's news, posted to the staff channels.

use diesel_async::AsyncPgConnection;

use super::emit;
use crate::credentials::{Event, Relay, RelayFuture};

/// Hands each [`Event`] of the credentials store to the staff channels.
///
/// Give it to the store as it is built, before anything else needs the
/// store, which is why it holds nothing: [`emit`] needs only the connection
/// the change is being made on.
///
/// ```ignore
/// let credentials = Credentials::builder(pool.clone(), &config, &roles)
///     .relay(anubis::staff_channels::CredentialRelay)
///     .start()
///     .await?;
/// ```
///
/// A change is posted as `credential.changed`, a near expiry as
/// `credential.expiring`, and a provider's first refusal as
/// `credential.failed`, inside the transaction that made it, so a
/// rolled-back change posts nothing. No event carries a value.
#[derive(Debug, Clone, Copy, Default)]
pub struct CredentialRelay;

impl Relay for CredentialRelay {
    fn relay<'a>(
        &'a self,
        connection: &'a mut AsyncPgConnection,
        event: &'a Event,
    ) -> RelayFuture<'a> {
        Box::pin(async move {
            emit(connection, event.kind(), event).await?;
            Ok(())
        })
    }
}
