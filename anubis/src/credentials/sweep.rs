//! What the store records and announces: seeds, changes, verdicts, and the daily pass.
//!
//! Every write ends here. A change is recorded in the audit log and handed to
//! the [`Relay`](super::Relay); a verdict moves the credential's bookkeeping
//! and, on a first refusal, tells operators; and [`CheckCredentials`] runs
//! once a day to check every credential that declares a check and to warn 14,
//! 7, and 1 days before an expiry.

use chrono::{DateTime, TimeDelta, Utc};
use diesel::prelude::*;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::event::{Change, Event};
use super::store::{self, EXPIRY_PROVIDER, EXPIRY_TYPED, Row, Write};
use super::{Backing, Catalog, Credentials, Definition, Error, SUBJECT, Verdict};
use crate::audit;
use crate::auth::secret_box;
use crate::jobs::{self, BoxError, Job};
use crate::notifications::{self, NewNotification};
use crate::roles::Action;
use crate::schema::{credentials, jobs as job_rows};

/// The queue [`CheckCredentials`] runs on.
///
/// Its own, because a check waits on a provider for up to a few seconds and
/// nothing else should queue behind one that is slow.
pub const QUEUE: &str = "credentials";

/// How long after one daily pass the next runs.
const CHECK_INTERVAL: TimeDelta = TimeDelta::days(1);

/// How many days before an expiry operators are warned, nearest last.
///
/// Each is sent once per expiry. Three, because the first gives time to
/// renew, the second is the reminder, and the last is the one that cannot be
/// missed.
const WARNING_DAYS: [i64; 3] = [14, 7, 1];

/// The advisory lock that serializes scheduling the daily pass.
///
/// The ASCII bytes of `ANUBIS` and a counter, the framework's convention; see
/// [`crate::db`]. Held while a process decides whether a pass is already
/// queued, so two instances booting together queue one between them.
const SCHEDULE_LOCK_KEY: i64 = 0x414E_5542_4953_0003;

/// The daily pass: check every credential that declares a check, then warn about expiries.
///
/// [`super::Builder::start`] queues the first one, and each pass queues the
/// next a day later. Register it on the worker of any one process:
///
/// ```ignore
/// .register(move |job: anubis::credentials::CheckCredentials| {
///     let credentials = credentials.clone();
///     async move { credentials.run_checks(job).await }
/// })
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckCredentials {
    /// When the pass was meant to run, for the log.
    pub scheduled_for: DateTime<Utc>,
}

impl Job for CheckCredentials {
    const KIND: &'static str = "check_credentials";
    const QUEUE: &'static str = QUEUE;
    // A pass is idempotent and the next one is a day away, so a pass that
    // keeps failing is worth an operator's eye in `dead_jobs` rather than
    // more attempts.
    const MAX_ATTEMPTS: i32 = 3;
}

impl Credentials {
    /// Queues the next daily pass, then runs this one.
    ///
    /// Each check's verdict is recorded as [`Credentials::verify`] records it,
    /// so a first refusal warns operators. A check that cannot run is logged
    /// and skipped, never failing the pass: one provider's outage must not
    /// hold up the others or the expiry warnings.
    ///
    /// # Errors
    /// Returns the database failure that stopped the pass, so the queue
    /// retries it.
    pub async fn run_checks(&self, job: CheckCredentials) -> Result<(), BoxError> {
        tracing::info!(
            credentials.scheduled_for = %job.scheduled_for,
            "checking every stored credential that declares a check \
             (scheduled for {{credentials.scheduled_for}})",
        );

        // Queued first, so a pass that fails and runs out of attempts still
        // leaves tomorrow's waiting. A retry of this one finds it there and
        // queues no other. The connection goes back to the pool at once,
        // because each check below takes one of its own to record.
        let backing = self.backing()?;
        let mut connection = backing.pool.get().await?;
        schedule(&mut connection, Utc::now() + CHECK_INTERVAL).await?;
        drop(connection);

        let names: Vec<String> = self
            .catalog()
            .iter()
            .filter(|definition| definition.is_checkable())
            .map(|definition| definition.name().to_owned())
            .filter(|name| self.get(name).is_some())
            .collect();
        for name in names {
            if let Err(error) = self.verify(&name).await {
                tracing::warn!(
                    credential.name = %name,
                    error.message = %error,
                    "{{credential.name}} could not be checked: {{error.message}}",
                );
            }
        }

        let mut connection = backing.pool.get().await?;
        warn_about_expiries(&mut connection, backing, self.catalog()).await?;
        Ok(())
    }
}

/// Queues a daily pass for `run_at`, unless one is already waiting.
///
/// A pass is "waiting" while no worker has claimed it, so the pass that is
/// running and asks this is never counted as the next one.
pub(super) async fn schedule(
    connection: &mut AsyncPgConnection,
    run_at: DateTime<Utc>,
) -> QueryResult<()> {
    connection
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            diesel::sql_query(format!("SELECT pg_advisory_xact_lock({SCHEDULE_LOCK_KEY})"))
                .execute(transaction)
                .await?;

            let waiting: bool = diesel::select(diesel::dsl::exists(
                job_rows::table
                    .filter(job_rows::kind.eq(CheckCredentials::KIND))
                    .filter(job_rows::locked_at.is_null()),
            ))
            .get_result(transaction)
            .await?;
            if waiting {
                return Ok(());
            }

            let delay = (run_at - Utc::now()).to_std().unwrap_or_default();
            let job = CheckCredentials {
                scheduled_for: run_at,
            };
            jobs::enqueue_in(transaction, &job, delay)
                .await
                .map_err(|error| diesel::result::Error::QueryBuilderError(Box::new(error)))?;
            Ok(())
        })
        .await
}

/// Seeds every declared credential the store has never held from `lookup`.
pub(super) async fn seed(
    backing: &Backing,
    catalog: &Catalog,
    lookup: &(dyn Fn(&str) -> Option<String> + Send + Sync),
) -> Result<(), Error> {
    let mut connection = backing.pool.get().await.map_err(Error::pool)?;

    for definition in catalog.iter() {
        let name = definition.name();
        let Some(value) = lookup(name).filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        // A name the store holds is never read from the environment again, so
        // a variable left behind is not held to anything either.
        let held: bool = diesel::select(diesel::dsl::exists(
            credentials::table.filter(credentials::name.eq(name)),
        ))
        .get_result(&mut connection)
        .await?;
        if held {
            tracing::debug!(
                credential.name = name,
                "{{credential.name}} is in the environment and the store; the store's is used",
            );
            continue;
        }
        definition
            .validated(&value)
            .map_err(|refusal| Error::invalid(format!("{name}: {refusal}")))?;

        let write = Write::value(name, definition.kind(), &backing.key, &value, None, None);
        let label = label(definition);
        let seeded = connection
            .transaction::<_, diesel::result::Error, _>(async |transaction| {
                let Some(id) = store::insert_new(transaction, &write).await? else {
                    return Ok(false);
                };
                let changed = Changed {
                    id,
                    name,
                    label: Some(&label),
                    change: Change::Set,
                    changes: audit::Changes::new(),
                };
                self::changed(transaction, backing, &audit::Context::system(), changed).await?;
                Ok(true)
            })
            .await?;

        if seeded {
            tracing::info!(
                credential.name = name,
                "seeded {{credential.name}} into the credentials store from the environment; \
                 the store is what is read from now on",
            );
        }
    }

    seal_declared_secrets(&mut connection, backing, catalog).await?;
    Ok(())
}

/// Seals every value stored in the clear under a name now declared a secret.
///
/// A setting an application later declares a secret keeps the plain row it
/// was stored as, so the boot that first meets the new declaration seals it.
/// Each value is rewritten only while it is still what was read, so a value
/// an operator replaces meanwhile is never overwritten. Nothing about it
/// changes but how it is kept, so nothing is audited.
async fn seal_declared_secrets(
    connection: &mut AsyncPgConnection,
    backing: &Backing,
    catalog: &Catalog,
) -> QueryResult<()> {
    let secrets: Vec<&str> = catalog
        .iter()
        .filter(|definition| definition.kind().is_secret())
        .map(Definition::name)
        .collect();
    let in_the_clear: Vec<(Uuid, String, String)> = credentials::table
        .filter(credentials::name.eq_any(&secrets))
        .filter(credentials::plain_value.is_not_null())
        .select((
            credentials::id,
            credentials::name,
            credentials::plain_value.assume_not_null(),
        ))
        .load(connection)
        .await?;

    for (id, name, plain) in in_the_clear {
        diesel::update(
            credentials::table
                .find(id)
                .filter(credentials::plain_value.eq(&plain)),
        )
        .set((
            credentials::sealed_value.eq(secret_box::encrypt(&backing.key, &plain)),
            credentials::plain_value.eq(None::<String>),
        ))
        .execute(connection)
        .await?;
        tracing::info!(
            credential.name = %name,
            "sealed {{credential.name}}, stored in the clear before it was declared a secret",
        );
    }
    Ok(())
}

/// One change to a credential, as it is audited and relayed.
pub(super) struct Changed<'a> {
    pub(super) id: Uuid,
    pub(super) name: &'a str,
    /// How people are told about it; `None` for a name nobody declared, which
    /// is audited and never relayed.
    pub(super) label: Option<&'a str>,
    pub(super) change: Change,
    pub(super) changes: audit::Changes,
}

/// Records `changed` in the audit log and hands it to the relay.
pub(super) async fn changed(
    connection: &mut AsyncPgConnection,
    backing: &Backing,
    context: &audit::Context,
    changed: Changed<'_>,
) -> QueryResult<()> {
    let action = match changed.change {
        Change::Set => audit::CREDENTIAL_SET,
        Change::Replaced => audit::CREDENTIAL_REPLACED,
        Change::ExpiryChanged => audit::CREDENTIAL_EXPIRY_CHANGED,
        Change::Cleared => audit::CREDENTIAL_CLEARED,
    };
    let event = audit::Event::new(action, SUBJECT)
        .subject(changed.id)
        .label(changed.name)
        .changes(changed.changes);
    audit::record(connection, context, &event).await?;

    let Some(label) = changed.label else {
        tracing::debug!(
            credential.name = changed.name,
            "{{credential.name}} is not declared, so its change is audited and not relayed",
        );
        return Ok(());
    };
    relay(
        connection,
        backing,
        Event::Changed {
            name: changed.name.to_owned(),
            label: label.to_owned(),
            change: changed.change,
            by: context.actor_name().map(str::to_owned),
        },
    )
    .await
}

/// Replaces a row's typed expiry, forgetting the warnings sent for the old one.
pub(super) async fn set_expiry(
    connection: &mut AsyncPgConnection,
    id: Uuid,
    expires_at: Option<DateTime<Utc>>,
) -> QueryResult<()> {
    diesel::update(credentials::table.find(id))
        .set((
            credentials::expires_at.eq(expires_at),
            credentials::expiry_source.eq(expires_at.map(|_expiry| EXPIRY_TYPED)),
            credentials::warned_days_before_expiry.eq(None::<i32>),
        ))
        .execute(connection)
        .await?;
    Ok(())
}

/// How a verdict was reached: by checking the value, or by using it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    /// A [`super::Check`] asked the provider.
    Check,
    /// The value was used for real, such as a filing GitHub answered.
    Use,
}

/// What a verdict is about: the credential, and the value the provider saw.
pub(super) struct About<'a> {
    pub(super) name: &'a str,
    /// `None` for a name nobody declared; see [`Changed::label`].
    pub(super) label: Option<&'a str>,
    /// The value that was checked or used, opened.
    pub(super) value: &'a str,
    pub(super) origin: Origin,
}

/// Records what a provider said about a stored value.
///
/// Records nothing for an unavailable verdict, which says nothing about the
/// value, for a name holding no value, and for a value replaced since it was
/// checked or used: a verdict is about the value the provider saw, and
/// recording it against its replacement would mark a working key refused, or
/// a refused one working.
pub(super) async fn record(
    connection: &mut AsyncPgConnection,
    backing: &Backing,
    about: About<'_>,
    verdict: &Verdict,
) -> QueryResult<()> {
    let name = about.name;
    let Some(row) = store::lock(connection, name).await?.filter(Row::has_value) else {
        tracing::debug!(
            credential.name = name,
            "a verdict about {{credential.name}} arrived after its value was cleared; ignored",
        );
        return Ok(());
    };
    let still_stored =
        super::opened(&backing.key, &row).is_ok_and(|stored| stored.expose() == about.value);
    if !still_stored {
        tracing::debug!(
            credential.name = name,
            "a verdict about {{credential.name}} arrived after its value was replaced; ignored",
        );
        return Ok(());
    }

    match verdict {
        Verdict::Working { expires_at } => {
            record_working(connection, backing, &about, &row, *expires_at).await
        }
        Verdict::Refused(refusal) => {
            record_refusal(connection, backing, &about, &row, refusal).await
        }
        Verdict::Unavailable(_reason) => Ok(()),
    }
}

/// Records that the provider accepted the value, and the expiry it stated.
async fn record_working(
    connection: &mut AsyncPgConnection,
    backing: &Backing,
    about: &About<'_>,
    row: &Row,
    stated: Option<DateTime<Utc>>,
) -> QueryResult<()> {
    let now = Utc::now();
    // A check proves only what it asks: a passing one leaves a refusal met
    // in use standing, since the use asked for something the check did not.
    let clears_refusal = about.origin == Origin::Use || !row.refused_in_use;
    if clears_refusal {
        diesel::update(credentials::table.find(row.id))
            .set((
                credentials::checked_at.eq(now),
                credentials::verified_at.eq(now),
                credentials::refused_at.eq(None::<DateTime<Utc>>),
                credentials::refusal.eq(None::<String>),
                credentials::refused_in_use.eq(false),
            ))
            .execute(connection)
            .await?;
    } else {
        diesel::update(credentials::table.find(row.id))
            .set(credentials::checked_at.eq(now))
            .execute(connection)
            .await?;
    }

    // The provider's word beats one typed in. Moving it forgets the warnings
    // the old date earned, and is a change like any other: audited, and
    // relayed, as the system's.
    let Some(expiry) = stated.filter(|expiry| row.expires_at != Some(*expiry)) else {
        return Ok(());
    };
    diesel::update(credentials::table.find(row.id))
        .set((
            credentials::expires_at.eq(expiry),
            credentials::expiry_source.eq(EXPIRY_PROVIDER),
            credentials::warned_days_before_expiry.eq(None::<i32>),
        ))
        .execute(connection)
        .await?;
    let changed = Changed {
        id: row.id,
        name: about.name,
        label: about.label,
        change: Change::ExpiryChanged,
        changes: audit::Changes::new().field(
            "expires_at",
            row.expires_at.map(|moment| moment.to_rfc3339()),
            Some(expiry.to_rfc3339()),
        ),
    };
    self::changed(connection, backing, &audit::Context::system(), changed).await
}

/// Records that the provider refused the value, telling operators the first time.
async fn record_refusal(
    connection: &mut AsyncPgConnection,
    backing: &Backing,
    about: &About<'_>,
    row: &Row,
    refusal: &str,
) -> QueryResult<()> {
    let now = Utc::now();
    let in_use = about.origin == Origin::Use || (row.refused_at.is_some() && row.refused_in_use);
    diesel::update(credentials::table.find(row.id))
        .set((
            credentials::checked_at.eq(now),
            credentials::refused_at.eq(row.refused_at.unwrap_or(now)),
            credentials::refusal.eq(refusal),
            credentials::refused_in_use.eq(in_use),
        ))
        .execute(connection)
        .await?;

    // Only the first refusal since it last worked is news; the daily pass
    // refusing it again tomorrow is not.
    if row.refused_at.is_some() {
        return Ok(());
    }
    // A name nobody declared is its owner's to tell people about.
    let Some(label) = about.label else {
        tracing::debug!(
            credential.name = about.name,
            "{{credential.name}} is not declared, so its refusal is recorded and not announced",
        );
        return Ok(());
    };
    let title = format!("{label} was refused");
    tell_operators(
        connection,
        backing,
        notifications::CREDENTIAL_FAILED,
        &title,
        Some(refusal),
    )
    .await?;
    let event = Event::Failed {
        name: about.name.to_owned(),
        label: label.to_owned(),
        refusal: refusal.to_owned(),
    };
    relay(connection, backing, event).await
}

/// Warns about every expiry that has reached a threshold it was not yet warned at.
async fn warn_about_expiries(
    connection: &mut AsyncPgConnection,
    backing: &Backing,
    catalog: &Catalog,
) -> QueryResult<()> {
    let now = Utc::now();

    for row in store::expiring(connection).await? {
        let Some(expires_at) = row.expires_at.filter(|_expiry| row.has_value()) else {
            continue;
        };
        let days_left = days_until(now, expires_at);
        let Some(due) = due_warning(days_left, row.warned_days_before_expiry) else {
            continue;
        };

        // A name nobody declared is its owner's to warn about.
        let Some(label) = catalog.get(&row.name).map(label) else {
            tracing::debug!(
                credential.name = %row.name,
                "{{credential.name}} is not declared, so its expiry is not warned about",
            );
            continue;
        };
        let warned = connection
            .transaction::<_, diesel::result::Error, _>(async |transaction| {
                // Marked under the row's lock, so two passes running at once
                // (a slow one and its retry) warn once between them.
                let Some(locked) = store::lock(transaction, &row.name).await? else {
                    return Ok(());
                };
                if locked.expires_at != Some(expires_at)
                    || due_warning(days_left, locked.warned_days_before_expiry).is_none()
                {
                    return Ok(());
                }
                diesel::update(credentials::table.find(locked.id))
                    .set(credentials::warned_days_before_expiry.eq(i32::try_from(due).ok()))
                    .execute(transaction)
                    .await?;

                let title = expiry_title(&label, days_left);
                let body = format!(
                    "Replace it before {} so it keeps working.",
                    expires_at.format("%B %-d, %Y")
                );
                tell_operators(
                    transaction,
                    backing,
                    notifications::CREDENTIAL_EXPIRING,
                    &title,
                    Some(&body),
                )
                .await?;
                let event = Event::Expiring {
                    name: locked.name.clone(),
                    label: label.clone(),
                    expires_at,
                    days_left,
                };
                relay(transaction, backing, event).await
            })
            .await;
        // One row that cannot be warned about (a relay that refuses the event,
        // a notification that cannot be written) must not stop the warnings
        // for every row after it.
        if let Err(error) = warned {
            tracing::error!(
                credential.name = %row.name,
                error.message = %error,
                "the expiry warning for {{credential.name}} could not be sent: {{error.message}}",
            );
        }
    }
    Ok(())
}

/// Whole days from `now` until `expires_at`, rounded up, and zero once it has passed.
fn days_until(now: DateTime<Utc>, expires_at: DateTime<Utc>) -> i64 {
    let left = expires_at - now;
    if left <= TimeDelta::zero() {
        return 0;
    }
    let whole_days = left.num_days();
    if left > TimeDelta::days(whole_days) {
        return whole_days + 1;
    }
    whole_days
}

/// The warning due `days_left` days before an expiry, when it was not sent yet.
///
/// The nearest threshold not before today. A pass missed for a week sends the
/// nearer warning alone rather than every one it skipped, and an expiry that
/// has passed is warned at the last threshold if it never was.
fn due_warning(days_left: i64, warned: Option<i32>) -> Option<i64> {
    let due = WARNING_DAYS
        .iter()
        .rev()
        .copied()
        .find(|threshold| days_left <= *threshold)?;
    let already_warned = warned.is_some_and(|warned| i64::from(warned) <= due);
    if already_warned {
        return None;
    }
    Some(due)
}

/// The notification's line for an expiry `days_left` days away.
fn expiry_title(label: &str, days_left: i64) -> String {
    match days_left {
        0 => format!("{label} has expired"),
        1 => format!("{label} expires tomorrow"),
        days => format!("{label} expires in {days} days"),
    }
}

/// How a definition is named in events and notifications.
pub(super) fn label(definition: &Definition) -> String {
    format!("{} {}", definition.group(), definition.label())
}

/// Hands `event` to the relay, when the application configured one.
async fn relay(
    connection: &mut AsyncPgConnection,
    backing: &Backing,
    event: Event,
) -> QueryResult<()> {
    match &backing.relay {
        Some(relay) => relay.relay(connection, &event).await,
        None => Ok(()),
    }
}

/// Notifies every account whose platform roles may read credentials.
async fn tell_operators(
    connection: &mut AsyncPgConnection,
    backing: &Backing,
    kind: &str,
    title: &str,
    body: Option<&str>,
) -> QueryResult<()> {
    let operators =
        notifications::platform_operators(connection, &backing.roles, Action::Read, SUBJECT)
            .await?;
    for user_id in operators {
        notifications::notify(
            connection,
            NewNotification {
                user_id,
                team_id: None,
                kind,
                title,
                body,
                href: Some(&backing.notification_href),
            },
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone, Utc};

    use super::{days_until, due_warning, expiry_title};

    #[test]
    fn days_left_round_up_and_stop_at_zero() {
        let now = Utc
            .with_ymd_and_hms(2026, 12, 6, 12, 0, 0)
            .single()
            .expect("valid");

        assert_eq!(days_until(now, now + TimeDelta::days(14)), 14);
        assert_eq!(
            days_until(now, now + TimeDelta::days(13) + TimeDelta::hours(1)),
            14
        );
        assert_eq!(days_until(now, now + TimeDelta::hours(1)), 1);
        assert_eq!(days_until(now, now), 0);
        assert_eq!(days_until(now, now - TimeDelta::days(3)), 0);
    }

    #[test]
    fn each_threshold_is_warned_once_nearest_first_after_a_gap() {
        assert_eq!(due_warning(20, None), None, "too early for any warning");
        assert_eq!(due_warning(14, None), Some(14));
        assert_eq!(due_warning(10, Some(14)), None, "14 was sent");
        assert_eq!(due_warning(7, Some(14)), Some(7));
        assert_eq!(due_warning(1, Some(7)), Some(1));
        assert_eq!(due_warning(1, Some(1)), None, "1 was sent");
        assert_eq!(
            due_warning(5, None),
            Some(7),
            "a missed week sends the nearer one alone"
        );
        assert_eq!(
            due_warning(0, None),
            Some(1),
            "an expiry nobody was warned about"
        );
        assert_eq!(due_warning(0, Some(1)), None);
    }

    #[test]
    fn the_title_says_how_near_it_is() {
        assert_eq!(
            expiry_title("Stripe Secret key", 7),
            "Stripe Secret key expires in 7 days"
        );
        assert_eq!(
            expiry_title("Stripe Secret key", 1),
            "Stripe Secret key expires tomorrow"
        );
        assert_eq!(
            expiry_title("Stripe Secret key", 0),
            "Stripe Secret key has expired"
        );
    }
}
