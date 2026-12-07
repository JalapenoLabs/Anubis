//! Credentials and settings kept in the database, changeable without a restart.
//!
//! A deployment's secrets (Stripe's keys, the SMTP relay, the DKIM key, each
//! sign-in provider's client, the GitHub token error reports are filed with,
//! and whatever the application declares) live in the `credentials` table
//! rather than in the environment. An operator replaces one from a settings
//! screen and every process uses the new value at once: no `.env` edit, no
//! restart. The environment keeps only what a process needs before it can
//! reach the database (`DATABASE_URL`, `REDIS_URL`, `ANUBIS_SECRET_KEY`) and
//! its process settings. The full design is in `docs/credentials.md`.
//!
//! # What a credential is
//!
//! One row per name, and a name is spelled like an environment variable
//! (`STRIPE_SECRET_KEY`). A [`Definition`] in the [`Catalog`] declares it: a
//! [`Kind::Secret`] is sealed with [`crate::auth::secret_box`] and never
//! handed back once stored (it is replaced, not read); a setting is stored as
//! written and shown to operators; a public setting is served to browsers too.
//! A credential may carry an expiry, typed in or stated by the provider, and a
//! [`Check`] that asks the provider whether it works, on demand and daily.
//!
//! # Reading
//!
//! [`Credentials`] is a cheap handle every process holds. Reads come from
//! memory ([`Credentials::get`], and the framework's own groups through
//! [`Credentials::stripe`], [`Credentials::smtp`], and
//! [`Credentials::oauth_providers`]), so a read never waits on the database.
//! Every process listens on Postgres's `anubis_credentials` channel, which a
//! trigger on the table notifies whenever a value changes, and reloads when it
//! hears it. Postgres rather than Redis, because Postgres is the one store
//! every deployment has and a notification is delivered only when the
//! transaction that wrote the value commits: a reader can never see a value
//! that was rolled back. A process that loses its listening connection
//! reloads everything when it reconnects, so nothing written in between is
//! missed.
//!
//! ```ignore
//! let credentials = Credentials::builder(pool.clone(), &config, &roles)
//!     .catalog(Catalog::framework().define(
//!         Definition::secret("OVH_APPLICATION_SECRET", "OVH", "Application secret"),
//!     ))
//!     .start()
//!     .await?;
//!
//! let mailer = Mailer::from_credentials(&credentials);
//! let secret = credentials.get("OVH_APPLICATION_SECRET");
//! ```
//!
//! # Writing
//!
//! [`Credentials::set`], [`Credentials::set_expiry`], and
//! [`Credentials::clear`] take the caller's connection, so a write joins the
//! transaction it belongs to, and each is recorded in the audit log and handed
//! to the application's [`Relay`] as a [`Event::Changed`], neither of which
//! ever carries the value. [`router`] is the operator surface over them.
//!
//! # From the environment, once
//!
//! [`Builder::start`] seeds every declared credential the store has never held
//! from the variable of the same name, so an application upgrading onto the
//! store keeps working with the `.env` it has. Once a name is in the store,
//! the environment is never read for it again: clearing a credential keeps its
//! row, so a variable left behind cannot bring a deleted secret back.
//!
//! # Warnings
//!
//! Operators (every account whose platform roles may read [`SUBJECT`]) are
//! notified 14, 7, and 1 days before an expiry and when a provider first
//! refuses a credential, and the same news goes to the [`Relay`] as
//! [`Event::Expiring`] and [`Event::Failed`]. The daily pass is the
//! [`CheckCredentials`] job.
//!
//! # Without a database
//!
//! [`Credentials::from_config`] is the environment's values, read once and
//! never refreshed, for tests and for an application that keeps its secrets
//! in the environment. It reads exactly as the store does and refuses writes.

mod catalog;
mod check;
mod event;
mod listener;
mod reporting;
mod rotation;
mod routes;
mod snapshot;
mod store;
mod sweep;

use std::backtrace::{Backtrace, BacktraceStatus};
use std::collections::BTreeMap;
use std::fmt::{self, Debug, Display, Formatter};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use diesel_async::{AsyncConnection, AsyncPgConnection};
use tokio::sync::oneshot;

#[doc(inline)]
pub use catalog::{
    Catalog, DKIM_DOMAIN, DKIM_PRIVATE_KEY, DKIM_SELECTOR, Definition, Kind, MAIL_FROM,
    REPORTING_GITHUB_REPOSITORY, REPORTING_GITHUB_TOKEN, SMTP_URL, STRIPE_SECRET_KEY,
    STRIPE_WEBHOOK_SECRET, TURNSTILE_SECRET_KEY, TURNSTILE_SITE_KEY, is_name,
};
#[doc(inline)]
pub use check::{
    Check, CheckFuture, GitHubRepository, SmtpLogin, StripeBalance, TurnstileSecret, Verdict,
};
#[doc(inline)]
pub use event::{CHANGED, Change, EXPIRING, Event, FAILED, Relay, RelayFuture};
#[doc(inline)]
pub use rotation::{Resealed, reseal_all};
#[doc(inline)]
pub use routes::router;
#[doc(inline)]
pub use snapshot::Secret;
#[doc(inline)]
pub use sweep::{CheckCredentials, QUEUE};

use self::snapshot::{Held, Snapshot};
use self::store::{Row, Write};
use self::sweep::{Changed, Origin};
use crate::audit;
use crate::auth::oauth::OauthProviderConfig;
use crate::auth::secret_box::{self, SecretKey};
use crate::config::{AppConfig, Environment, SmtpConfig, StripeConfig};
use crate::db::DbPool;
use crate::roles::RoleSet;

/// The permission subject operators are granted to read and change credentials.
///
/// Named only by platform roles, so it never enters an organization's role
/// vocabulary:
///
/// ```yaml
/// operator:
///   scopes: [platform]
///   models:
///     Platform::Credential: [manage]
/// ```
pub const SUBJECT: &str = "Platform::Credential";

/// The Postgres channel the table's trigger notifies on when a value changes.
const CHANNEL: &str = "anubis_credentials";

/// Where an operator's notification about a credential leads by default.
///
/// The starter's settings screen. An application serving it elsewhere names
/// its own with [`Builder::notification_href`].
pub const DEFAULT_NOTIFICATION_HREF: &str = "/operator/credentials";

/// The deployment's credentials, read from memory and kept current.
///
/// Cloning is cheap: every clone shares one snapshot and one listener, which
/// stops once the last clone is dropped.
#[derive(Clone)]
pub struct Credentials {
    inner: Arc<Inner>,
}

struct Inner {
    catalog: Catalog,
    /// The database behind the values; absent for the environment's.
    backing: Option<Backing>,
    /// The one process setting a group reads: where Stripe's API lives.
    stripe_api_base: String,
    /// Which deployment this is, so a consumer can say what production lacks.
    environment: Environment,
    snapshot: RwLock<Arc<Snapshot>>,
    /// Numbers every read of the table as it starts. A snapshot carries its
    /// read's number and replaces only an older one, so two reads racing
    /// cannot put the older one back, and no read holds a lock while it waits
    /// on the database.
    reads: AtomicU64,
    /// Dropped with the last handle, which is what stops the listener.
    _stop_listening: Option<oneshot::Sender<()>>,
}

/// What a store-backed handle needs beyond the values.
struct Backing {
    pool: DbPool,
    key: SecretKey,
    roles: RoleSet,
    relay: Option<Arc<dyn Relay>>,
    notification_href: String,
}

impl Credentials {
    /// The environment's values, for tests and for an application without a store.
    ///
    /// Reads exactly as the store does, from the variables [`AppConfig`]
    /// already validated, and never changes. Writes, checks, and the operator
    /// routes refuse with [`Error::is_environment`].
    ///
    /// Announces in production when billing is off for want of Stripe's keys,
    /// as the store does once it loads; build it once and hand it to every
    /// consumer.
    #[must_use]
    pub fn from_config(config: &AppConfig) -> Self {
        let credentials = Self::environment(config);
        warn_about_missing_billing(&credentials);
        credentials
    }

    /// The environment's values, without the startup announcement.
    ///
    /// For the framework's own fallback when an application hands a consumer
    /// no credentials, which would otherwise announce the same thing twice.
    pub(crate) fn environment(config: &AppConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                catalog: Catalog::framework(),
                backing: None,
                stripe_api_base: config.stripe_api_base.clone(),
                environment: config.environment,
                snapshot: RwLock::new(Arc::new(Snapshot::environment(config))),
                reads: AtomicU64::new(0),
                _stop_listening: None,
            }),
        }
    }

    /// Starts building the store over `pool`.
    ///
    /// `config` supplies the key values are sealed with and where Stripe
    /// lives; `roles` decides which operators are told about an expiry or a
    /// refusal. See [`Builder`] for the rest.
    #[must_use]
    pub fn builder(pool: DbPool, config: &AppConfig, roles: &RoleSet) -> Builder {
        Builder {
            pool,
            key: config.secret_key.clone(),
            environment: config.environment,
            stripe_api_base: config.stripe_api_base.clone(),
            roles: roles.clone(),
            catalog: Catalog::framework(),
            relay: None,
            seed: Box::new(|name| std::env::var(name).ok()),
            notification_href: DEFAULT_NOTIFICATION_HREF.to_owned(),
        }
    }

    /// The declared credentials.
    #[must_use]
    pub fn catalog(&self) -> &Catalog {
        &self.inner.catalog
    }

    /// The value stored under `name`, or `None` while there is none.
    ///
    /// A sealed value that the key cannot open reads as `None` too, and is
    /// listed in [`Credentials::problems`].
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Secret> {
        self.snapshot()
            .values
            .get(name)
            .map(|held| held.value.clone())
    }

    /// Every public setting, by name: what a browser may be served.
    #[must_use]
    pub fn public_settings(&self) -> BTreeMap<String, String> {
        self.snapshot()
            .values
            .iter()
            .filter(|(_name, held)| held.public)
            .map(|(name, held)| (name.clone(), held.value.expose().to_owned()))
            .collect()
    }

    /// Stripe's credentials, when a key is stored.
    #[must_use]
    pub fn stripe(&self) -> Option<StripeConfig> {
        self.snapshot().stripe.clone()
    }

    /// The SMTP relay, its sender, and the DKIM key, when a relay is stored.
    #[must_use]
    pub fn smtp(&self) -> Option<SmtpConfig> {
        self.snapshot().smtp.clone()
    }

    /// The sign-in providers whose client id and secret are both stored.
    #[must_use]
    pub fn oauth_providers(&self) -> Vec<OauthProviderConfig> {
        self.snapshot().oauth.clone()
    }

    /// What the framework cannot use, in sentences an operator reads.
    ///
    /// A group that does not fit together (a relay without a sender, a webhook
    /// secret without a key) and a value the key cannot open. Each reads as
    /// unset until it is fixed.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        self.snapshot().problems.clone()
    }

    /// Whether this is a production deployment, for a consumer warning about what it lacks.
    pub(crate) fn is_production(&self) -> bool {
        self.inner.environment.is_production()
    }

    /// Whether the values come from the database, rather than the environment.
    #[must_use]
    pub fn is_stored(&self) -> bool {
        self.inner.backing.is_some()
    }

    /// Where Stripe's API lives, for the calls made with a stored key.
    pub(crate) fn stripe_api_base(&self) -> &str {
        &self.inner.stripe_api_base
    }

    fn snapshot(&self) -> Arc<Snapshot> {
        let snapshot = self
            .inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(&snapshot)
    }

    fn backing(&self) -> Result<&Backing, Error> {
        self.inner.backing.as_ref().ok_or_else(Error::environment)
    }

    /// Reloads every value from the database now.
    ///
    /// Every process reloads on its own when a value changes; this is for the
    /// process that just wrote one and must read it back at once, such as the
    /// operator route that answers with the change it made. A no-op for the
    /// environment's values.
    ///
    /// # Errors
    /// Returns an [`Error`] when the database cannot be read.
    pub async fn refresh(&self) -> Result<(), Error> {
        let Some(backing) = self.inner.backing.as_ref() else {
            return Ok(());
        };
        let mut connection = backing.pool.get().await.map_err(Error::pool)?;
        self.reload(&mut connection).await
    }

    /// Reads every value over `connection` and swaps the new snapshot in.
    ///
    /// The listener reloads over its own connection rather than the pool's,
    /// so hearing a change never waits on, or opens, a pooled connection.
    async fn reload(&self, connection: &mut AsyncPgConnection) -> Result<(), Error> {
        let backing = self.backing()?;
        let generation = self.inner.reads.fetch_add(1, Ordering::Relaxed) + 1;
        let rows = store::with_values(connection).await?;

        let held = self.snapshot();
        let mut values = BTreeMap::new();
        let mut problems = Vec::new();
        for row in rows {
            match opened(&backing.key, &row) {
                Ok(value) => {
                    // Public because the declaration says so today, which is
                    // what keeps a setting since declared a secret off the
                    // public endpoint whatever its row still holds.
                    let public = self
                        .inner
                        .catalog
                        .get(&row.name)
                        .is_some_and(|definition| definition.kind() == Kind::PublicSetting);
                    values.insert(row.name, Held { value, public });
                }
                Err(error) => {
                    // Sealed under a key this process does not have: a process
                    // still on the old key while a rotation reseals, or a key
                    // that changed. The value this process held before stays
                    // in use, stale rather than switched off; with none, it
                    // reads as unset and the operator replaces it.
                    tracing::error!(
                        credential.name = %row.name,
                        error.message = %error,
                        "the stored credential {{credential.name}} cannot be opened with \
                         ANUBIS_SECRET_KEY: {{error.message}}",
                    );
                    problems.push(format!(
                        "{} cannot be opened with this process's ANUBIS_SECRET_KEY. Give every \
                         process the key it was sealed with, or replace it.",
                        row.name
                    ));
                    if let Some(kept) = held.values.get(&row.name) {
                        values.insert(row.name, kept.clone());
                    }
                }
            }
        }

        let snapshot = Snapshot::build(generation, values, &self.inner.stripe_api_base, problems);
        for problem in &snapshot.problems {
            tracing::warn!(
                credential.problem = %problem,
                "a stored credential cannot be used: {{credential.problem}}",
            );
        }

        let mut installed = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A read that started before the installed one finished after it,
        // so what it holds is older.
        if installed.generation < generation {
            *installed = Arc::new(snapshot);
        }
        Ok(())
    }

    /// Stores `value` under `name`, replacing any value it held.
    ///
    /// A declared credential is held to its validator and stored as its kind
    /// says; a name nobody declared (a feature keeping a value of its own, such
    /// as one channel's webhook address) is stored as a secret. `expires_at` is
    /// a typed-in expiry, and `None` clears any the old value had: a new value
    /// has a life of its own. Everything known about the old value (when it
    /// was checked, what the provider said) is cleared with it.
    ///
    /// Runs in a transaction on `connection`, or in a savepoint of the caller's.
    /// Every process reads the value once that commits; this one at once after
    /// [`Credentials::refresh`].
    ///
    /// # Errors
    /// Returns an [`Error`] that [`Error::is_invalid`] reports for a malformed
    /// name or a value the definition refuses, [`Error::is_environment`] for
    /// the environment's values, and a database failure otherwise, including
    /// one the [`Relay`] returned.
    pub async fn set(
        &self,
        connection: &mut AsyncPgConnection,
        context: &audit::Context,
        name: &str,
        value: &str,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<(), Error> {
        let backing = self.backing()?;
        let kind = self.writable_kind(name, value)?;
        let label = self.label(name);
        let write = Write::value(
            name,
            kind,
            &backing.key,
            value,
            expires_at,
            context.actor_id(),
        );

        connection
            .transaction::<_, diesel::result::Error, _>(async |transaction| {
                let before = store::lock(transaction, name).await?;
                let id = store::upsert(transaction, &write).await?;

                let change = if before.as_ref().is_some_and(Row::has_value) {
                    Change::Replaced
                } else {
                    Change::Set
                };
                let previous_expiry = before.and_then(|row| row.expires_at);
                let changed = Changed {
                    id,
                    name,
                    label: label.as_deref(),
                    change,
                    changes: expiry_changes(previous_expiry, expires_at),
                };
                sweep::changed(transaction, backing, context, changed).await
            })
            .await?;
        Ok(())
    }

    /// Replaces only the expiry of the value stored under `name`.
    ///
    /// For an expiry the operator learns after storing the value. `None`
    /// clears it. Warnings already sent for the old date are forgotten, so the
    /// new date is warned about in its turn.
    ///
    /// # Errors
    /// Returns an [`Error`] that [`Error::is_unset`] reports when nothing is
    /// stored under `name`, [`Error::is_environment`] for the environment's
    /// values, and a database failure otherwise.
    pub async fn set_expiry(
        &self,
        connection: &mut AsyncPgConnection,
        context: &audit::Context,
        name: &str,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<(), Error> {
        let backing = self.backing()?;
        let label = self.label(name);

        connection
            .transaction::<_, Error, _>(async |transaction| {
                let row = store::lock(transaction, name)
                    .await?
                    .filter(Row::has_value)
                    .ok_or_else(|| Error::unset(name))?;
                sweep::set_expiry(transaction, row.id, expires_at).await?;

                let changed = Changed {
                    id: row.id,
                    name,
                    label: label.as_deref(),
                    change: Change::ExpiryChanged,
                    changes: expiry_changes(row.expires_at, expires_at),
                };
                sweep::changed(transaction, backing, context, changed).await?;
                Ok(())
            })
            .await
    }

    /// Clears the value stored under `name`.
    ///
    /// The row stays, holding no value, so the environment never seeds the
    /// name again. Clearing what holds nothing does nothing.
    ///
    /// # Errors
    /// Returns an [`Error`] that [`Error::is_environment`] reports for the
    /// environment's values, and a database failure otherwise.
    pub async fn clear(
        &self,
        connection: &mut AsyncPgConnection,
        context: &audit::Context,
        name: &str,
    ) -> Result<(), Error> {
        let backing = self.backing()?;
        let label = self.label(name);
        let write = Write::cleared(name, context.actor_id());

        connection
            .transaction::<_, diesel::result::Error, _>(async |transaction| {
                let Some(before) = store::lock(transaction, name).await? else {
                    tracing::debug!(
                        credential.name = name,
                        "clearing {{credential.name}} did nothing: it was never stored",
                    );
                    return Ok(());
                };
                if !before.has_value() {
                    tracing::debug!(
                        credential.name = name,
                        "clearing {{credential.name}} did nothing: it holds no value",
                    );
                    return Ok(());
                }

                let id = store::upsert(transaction, &write).await?;
                let changed = Changed {
                    id,
                    name,
                    label: label.as_deref(),
                    change: Change::Cleared,
                    changes: expiry_changes(before.expires_at, None),
                };
                sweep::changed(transaction, backing, context, changed).await
            })
            .await?;
        Ok(())
    }

    /// Asks the provider whether the value stored under `name` works, and records the answer.
    ///
    /// The answer is recorded as [`Credentials::record`] records one, warning
    /// operators on a first refusal.
    ///
    /// # Errors
    /// Returns an [`Error`] that [`Error::is_unknown`] reports for a name that
    /// declares no check, [`Error::is_unset`] when nothing readable is stored,
    /// [`Error::is_environment`] for the environment's values, and a database
    /// failure otherwise.
    pub async fn verify(&self, name: &str) -> Result<Verdict, Error> {
        self.backing()?;
        let check = self
            .inner
            .catalog
            .get(name)
            .and_then(Definition::checker)
            .ok_or_else(|| Error::unknown(name))?;
        let value = self.get(name).ok_or_else(|| Error::unset(name))?;

        let verdict = check.check(value.expose(), self).await;
        self.recorded(name, value.expose(), &verdict, Origin::Check)
            .await?;
        Ok(verdict)
    }

    /// Records what a provider said when `value`, stored under `name`, was used.
    ///
    /// For a verdict reached by using the credential rather than checking it,
    /// such as a filing GitHub refused. `value` is the value that was used: a
    /// verdict about a value since replaced is about nothing stored, and is
    /// dropped. Working moves when it last worked and takes the expiry the
    /// provider stated; refused keeps the provider's words and, the first time
    /// since it last worked, tells operators and the [`Relay`]; unavailable is
    /// logged and records nothing, since it says nothing about the value. A
    /// refusal met in use is cleared only by a use that works or a new value,
    /// never by a check, which proves only what it asks.
    ///
    /// # Errors
    /// Returns an [`Error`] that [`Error::is_environment`] reports for the
    /// environment's values, and a database failure otherwise.
    pub async fn record(&self, name: &str, value: &str, verdict: &Verdict) -> Result<(), Error> {
        self.recorded(name, value, verdict, Origin::Use).await
    }

    /// Records a verdict about `value`, reached the way `origin` says.
    async fn recorded(
        &self,
        name: &str,
        value: &str,
        verdict: &Verdict,
        origin: Origin,
    ) -> Result<(), Error> {
        let backing = self.backing()?;
        if let Verdict::Unavailable(reason) = verdict {
            tracing::warn!(
                credential.name = name,
                credential.reason = %reason,
                "{{credential.name}} could not be checked: {{credential.reason}}",
            );
            return Ok(());
        }

        let label = self.label(name);
        let mut connection = backing.pool.get().await.map_err(Error::pool)?;
        connection
            .transaction::<_, diesel::result::Error, _>(async |transaction| {
                let about = sweep::About {
                    name,
                    label: label.as_deref(),
                    value,
                    origin,
                };
                sweep::record(transaction, backing, about, verdict).await
            })
            .await?;
        Ok(())
    }

    /// The kind a write of `value` under `name` stores, once both are accepted.
    fn writable_kind(&self, name: &str, value: &str) -> Result<Kind, Error> {
        if !is_name(name) {
            return Err(Error::invalid(
                "A credential's name is spelled like an environment variable, e.g. \
                 STRIPE_SECRET_KEY.",
            ));
        }
        match self.inner.catalog.get(name) {
            Some(definition) => {
                definition.validated(value).map_err(Error::invalid)?;
                Ok(definition.kind())
            }
            None if value.trim().is_empty() => Err(Error::invalid("A value is required.")),
            None => Ok(Kind::Secret),
        }
    }

    /// How events and notifications name `name`: its group and label.
    ///
    /// `None` for a name nobody declared. Such a name belongs to the feature
    /// that keeps it (one staff channel's address), which tells people about
    /// it in its own words, so the store relays nothing about it and tells no
    /// operator: their screen does not list it, and a notice naming a raw
    /// `STAFF_CHANNEL_...` would lead nowhere.
    fn label(&self, name: &str) -> Option<String> {
        self.inner.catalog.get(name).map(sweep::label)
    }
}

impl Debug for Credentials {
    /// Names the source and the generation, and nothing a value could leak through.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("stored", &self.inner.backing.is_some())
            .field("generation", &self.snapshot().generation)
            .finish_non_exhaustive()
    }
}

/// Opens a row's value: unsealed when it is a secret, as written otherwise.
fn opened(key: &SecretKey, row: &Row) -> Result<Secret, secret_box::Error> {
    match (&row.sealed_value, &row.plain_value) {
        (Some(sealed), _) => secret_box::decrypt(key, sealed).map(Secret::new),
        (None, Some(plain)) => Ok(Secret::new(plain.clone())),
        (None, None) => Ok(Secret::new(String::new())),
    }
}

/// The audit change set of an expiry moving from `before` to `after`.
///
/// The only field a credential's audit row ever names: its value is a secret
/// or may as well be, so it is never in a change set.
fn expiry_changes(before: Option<DateTime<Utc>>, after: Option<DateTime<Utc>>) -> audit::Changes {
    let changes = audit::Changes::new();
    if before == after {
        return changes;
    }
    changes.field(
        "expires_at",
        before.map(|moment| moment.to_rfc3339()),
        after.map(|moment| moment.to_rfc3339()),
    )
}

/// Reads a variable by name, as the environment does.
type Lookup = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Builds the store: what it declares, whom it tells, and where it seeds from.
pub struct Builder {
    pool: DbPool,
    key: SecretKey,
    environment: Environment,
    stripe_api_base: String,
    roles: RoleSet,
    catalog: Catalog,
    relay: Option<Arc<dyn Relay>>,
    seed: Lookup,
    notification_href: String,
}

impl Builder {
    /// Declares these credentials instead of [`Catalog::framework`] alone.
    ///
    /// Start from [`Catalog::framework`] and [`Catalog::define`] the
    /// application's own, or the framework's credentials go undeclared.
    #[must_use]
    pub fn catalog(mut self, catalog: Catalog) -> Self {
        self.catalog = catalog;
        self
    }

    /// Hands every [`Event`] to `relay`, inside the transaction that caused it.
    #[must_use]
    pub fn relay(mut self, relay: impl Relay) -> Self {
        self.relay = Some(Arc::new(relay));
        self
    }

    /// Seeds from `lookup` instead of the process environment.
    ///
    /// For tests; a deployment seeds from the variables it has.
    #[must_use]
    pub fn seed_from(
        mut self,
        lookup: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.seed = Box::new(lookup);
        self
    }

    /// Where an operator's notification about a credential leads.
    ///
    /// Defaults to [`DEFAULT_NOTIFICATION_HREF`], the starter's settings screen.
    #[must_use]
    pub fn notification_href(mut self, href: impl Into<String>) -> Self {
        self.notification_href = href.into();
        self
    }

    /// Seeds what the environment holds, loads every value, and starts listening.
    ///
    /// # Errors
    /// Returns an [`Error`] when an environment value seeding a declared
    /// credential fails its validator, or when the database cannot be reached.
    /// Both stop the boot, as a malformed variable always has.
    pub async fn start(self) -> Result<Credentials, Error> {
        let backing = Backing {
            pool: self.pool,
            key: self.key,
            roles: self.roles,
            relay: self.relay,
            notification_href: self.notification_href,
        };
        sweep::seed(&backing, &self.catalog, self.seed.as_ref()).await?;

        let (stop_listening, stopped) = oneshot::channel();
        let pool = backing.pool.clone();
        let credentials = Credentials {
            inner: Arc::new(Inner {
                catalog: self.catalog,
                backing: Some(backing),
                stripe_api_base: self.stripe_api_base,
                environment: self.environment,
                snapshot: RwLock::new(Arc::new(Snapshot::default())),
                reads: AtomicU64::new(0),
                _stop_listening: Some(stop_listening),
            }),
        };

        // Listening before the first load, on a connection of its own, means
        // a change committed in between is either in the load or notified
        // after it. Starting it here rather than in the listener means the
        // boot fails if the store cannot keep current, and that no connection
        // is left half-open by a listener still dialing when a test ends.
        let mut connection = listener::connect(&pool).await?;
        credentials.reload(&mut connection).await?;

        // The first pass runs as soon as a worker reaches it, unless one is
        // already waiting from an earlier boot.
        sweep::schedule(&mut connection, Utc::now()).await?;

        tokio::spawn(listener::listen(
            Arc::downgrade(&credentials.inner),
            pool,
            connection,
            stopped,
        ));

        warn_about_missing_billing(&credentials);
        Ok(credentials)
    }
}

impl Debug for Builder {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("catalog", &self.catalog)
            .field("relay", &self.relay.is_some())
            .field("notification_href", &self.notification_href)
            .finish_non_exhaustive()
    }
}

/// Announces, in production, that billing is off or deaf for want of Stripe's keys.
///
/// Each is a legitimate shape (an application that charges nothing), so these
/// are warnings, but each is also the likeliest reason a production deployment
/// misbehaves in billing. The mail relay is the mailer's to announce, since
/// the mailer is what falls back to the log.
fn warn_about_missing_billing(credentials: &Credentials) {
    if !credentials.is_production() {
        return;
    }

    let Some(stripe) = credentials.stripe() else {
        tracing::warn!(
            "STRIPE_SECRET_KEY is not set: billing is disabled, every organization is on the \
             free plan, and checkout and the customer portal answer 503 until it is",
        );
        return;
    };
    if stripe.webhook_secret().is_none() {
        // Billing that takes money without hearing what happened to it is
        // worse than billing that is switched off.
        tracing::warn!(
            "STRIPE_WEBHOOK_SECRET is not set while billing is enabled: the receiver refuses \
             every event, so a completed checkout will charge the customer and leave this \
             application on the free plan",
        );
    }
}

/// What went wrong reading or writing a credential.
#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    message: String,
    backtrace: Backtrace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorKind {
    Invalid,
    Unknown,
    Unset,
    Environment,
    Database,
}

impl Error {
    fn new(kind: ErrorKind, message: String) -> Self {
        Self {
            kind,
            message,
            backtrace: Backtrace::capture(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, message.into())
    }

    fn unknown(name: &str) -> Self {
        Self::new(
            ErrorKind::Unknown,
            format!("No credential named {name} is declared, or it declares no check."),
        )
    }

    fn unset(name: &str) -> Self {
        Self::new(
            ErrorKind::Unset,
            format!("Nothing readable is stored as {name}."),
        )
    }

    fn environment() -> Self {
        Self::new(
            ErrorKind::Environment,
            "This deployment reads its credentials from the environment, so they are changed \
             there."
                .to_owned(),
        )
    }

    fn pool(source: impl Display) -> Self {
        Self::new(
            ErrorKind::Database,
            format!("the database could not be reached: {source}"),
        )
    }

    /// Returns `true` for a malformed name or a value its definition refuses.
    #[must_use]
    pub fn is_invalid(&self) -> bool {
        self.kind == ErrorKind::Invalid
    }

    /// Returns `true` for a name no definition declares, or one without a check.
    #[must_use]
    pub fn is_unknown(&self) -> bool {
        self.kind == ErrorKind::Unknown
    }

    /// Returns `true` when nothing readable is stored under the name.
    #[must_use]
    pub fn is_unset(&self) -> bool {
        self.kind == ErrorKind::Unset
    }

    /// Returns `true` for a write to the environment's values, which cannot be written.
    #[must_use]
    pub fn is_environment(&self) -> bool {
        self.kind == ErrorKind::Environment
    }

    /// The failure on its own, without the backtrace [`Display`] adds.
    ///
    /// Never quotes a value. For an invalid value it is the sentence an
    /// operator reads.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl From<diesel::result::Error> for Error {
    fn from(source: diesel::result::Error) -> Self {
        Self::new(
            ErrorKind::Database,
            format!("a credential query failed: {source}"),
        )
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if self.backtrace.status() == BacktraceStatus::Captured {
            write!(f, "\n{}", self.backtrace)?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}
