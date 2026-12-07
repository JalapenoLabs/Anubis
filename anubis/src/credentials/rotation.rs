//! Sealing every stored secret again under a new `ANUBIS_SECRET_KEY`.
//!
//! A rotation keeps the old key readable as `ANUBIS_PREVIOUS_SECRET_KEY`
//! while [`reseal_all`] walks every column the framework seals into (the
//! credentials, TOTP seeds, and outgoing webhook signing secrets) and seals
//! each value the previous key opens again under the current one. Run it
//! twice and the second pass writes nothing; once it reports nothing left on
//! the previous key, the previous key can be dropped. `anubis secret rotate`
//! is this function behind a command line. An application that seals values
//! into tables of its own reseals them the same way, with
//! [`crate::auth::secret_box::reseal`].

use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use uuid::Uuid;

use crate::auth::secret_box::{self, SecretKey};
use crate::schema::{credentials, user_mfa, webhook_endpoints};

/// What one pass of [`reseal_all`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resealed {
    /// Values only the previous key opened, now sealed under the current one.
    pub resealed: u64,
    /// Values the current key already opened, left alone.
    pub current: u64,
    /// Values neither key opens, by table and row, left alone: lost to both
    /// keys, so whoever owns each has to set it again.
    pub unreadable: Vec<String>,
}

impl Resealed {
    /// Counts one value's outcome.
    fn count(&mut self, outcome: &Outcome, place: impl FnOnce() -> String) {
        match outcome {
            Outcome::Resealed(_fresh) => self.resealed += 1,
            Outcome::Current => self.current += 1,
            Outcome::Unreadable => self.unreadable.push(place()),
        }
    }
}

/// What becomes of one sealed value.
enum Outcome {
    /// Only the previous key opened it; this is it under the current one.
    Resealed(String),
    Current,
    Unreadable,
}

impl Outcome {
    fn of(key: &SecretKey, sealed: &str) -> Self {
        match secret_box::reseal(key, sealed) {
            Ok(Some(fresh)) => Self::Resealed(fresh),
            Ok(None) => Self::Current,
            Err(_error) => Self::Unreadable,
        }
    }
}

/// Seals every value the framework stores under `key`'s current key.
///
/// `key` carries the previous key with [`SecretKey::with_previous`]; without
/// one, nothing can be resealed and the pass only counts. Each value is
/// rewritten only if it is still what was read, so a value an operator
/// replaces mid-pass is never overwritten with the old one.
///
/// # Errors
/// Returns the query error that stopped the pass. Everything resealed before
/// it stays resealed, and running the pass again finishes the job.
pub async fn reseal_all(
    connection: &mut AsyncPgConnection,
    key: &SecretKey,
) -> QueryResult<Resealed> {
    let mut resealed = Resealed::default();

    let stored: Vec<(Uuid, String, String)> = credentials::table
        .filter(credentials::sealed_value.is_not_null())
        .select((
            credentials::id,
            credentials::name,
            credentials::sealed_value.assume_not_null(),
        ))
        .load(connection)
        .await?;
    for (id, name, sealed) in stored {
        let outcome = Outcome::of(key, &sealed);
        if let Outcome::Resealed(fresh) = &outcome {
            diesel::update(
                credentials::table
                    .find(id)
                    .filter(credentials::sealed_value.eq(&sealed)),
            )
            .set(credentials::sealed_value.eq(fresh))
            .execute(connection)
            .await?;
        }
        resealed.count(&outcome, || format!("credentials {name}"));
    }

    let seeds: Vec<(Uuid, String)> = user_mfa::table
        .select((user_mfa::user_id, user_mfa::totp_secret))
        .load(connection)
        .await?;
    for (user_id, sealed) in seeds {
        let outcome = Outcome::of(key, &sealed);
        if let Outcome::Resealed(fresh) = &outcome {
            diesel::update(
                user_mfa::table
                    .find(user_id)
                    .filter(user_mfa::totp_secret.eq(&sealed)),
            )
            .set(user_mfa::totp_secret.eq(fresh))
            .execute(connection)
            .await?;
        }
        resealed.count(&outcome, || format!("user_mfa {user_id}"));
    }

    let endpoints: Vec<(Uuid, String)> = webhook_endpoints::table
        .select((webhook_endpoints::id, webhook_endpoints::secret))
        .load(connection)
        .await?;
    for (id, sealed) in endpoints {
        let outcome = Outcome::of(key, &sealed);
        if let Outcome::Resealed(fresh) = &outcome {
            diesel::update(
                webhook_endpoints::table
                    .find(id)
                    .filter(webhook_endpoints::secret.eq(&sealed)),
            )
            .set(webhook_endpoints::secret.eq(fresh))
            .execute(connection)
            .await?;
        }
        resealed.count(&outcome, || format!("webhook_endpoints {id}"));
    }

    Ok(resealed)
}
