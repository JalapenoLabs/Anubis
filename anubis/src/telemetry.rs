//! Structured logging and tracing for Anubis applications.
//!
//! [`init`] installs the global [`tracing`] subscriber every Anubis application
//! logs through. Events are structured (named properties over formatted
//! strings), and filtering follows standard `tracing` conventions: `RUST_LOG`
//! wins when set, otherwise the environment picks a default (`debug` in
//! development, `info` everywhere else).
//!
//! Call [`init`] once, first thing in `main`. A second call returns an
//! [`Error`], since the global subscriber can only be installed once per
//! process. Because it is the first thing with both a live subscriber and the
//! configuration in hand, [`init`] also announces configuration that is fine
//! locally and costly in a live deployment: the built-in `ANUBIS_SECRET_KEY`
//! fallback, a key rotation left half done, and a production deployment with
//! no frontend. Whether Stripe and a mail relay are configured is
//! [`crate::credentials`]'s to announce, once the store has loaded.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::fmt::{self, Display, Formatter};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

use crate::config::AppConfig;
use crate::reporting::{ErrorLayer, Reporter};

/// Installs the global tracing subscriber for the application.
///
/// Also warns about risky defaults that are in effect.
///
/// # Errors
/// Returns an [`Error`] when a global subscriber is already installed.
pub fn init(config: &AppConfig) -> Result<(), Error> {
    tracing_subscriber::fmt()
        .with_env_filter(filter(config))
        .try_init()
        .map_err(Error::from_source)?;

    warn_about_risky_defaults(config);
    Ok(())
}

/// [`init`], with every `ERROR` event also reported through `reporter`.
///
/// The subscriber an application installs when it files its own failures as
/// issues; see [`crate::reporting`]. The formatter and the filter are the same
/// as [`init`]'s, and the [`ErrorLayer`] sits beside them, so a line that is
/// filtered out of the log is never reported either.
///
/// # Errors
/// Returns an [`Error`] when a global subscriber is already installed.
pub fn init_with_reporting(config: &AppConfig, reporter: &Reporter) -> Result<(), Error> {
    tracing_subscriber::registry()
        .with(filter(config))
        .with(tracing_subscriber::fmt::layer())
        .with(ErrorLayer::new(reporter.clone()))
        .try_init()
        .map_err(|error| Error::from_source(Box::new(error)))?;

    warn_about_risky_defaults(config);
    Ok(())
}

/// What is logged: `RUST_LOG` when it is set, otherwise the environment's
/// default, `debug` in development and `info` everywhere else.
fn filter(config: &AppConfig) -> EnvFilter {
    let default_directive = if config.environment.is_development() {
        "debug"
    } else {
        "info"
    };

    EnvFilter::try_from_default_env().unwrap_or_else(|_error| EnvFilter::new(default_directive))
}

/// Announces defaults that are fine locally and costly anywhere else.
fn warn_about_risky_defaults(config: &AppConfig) {
    if config.secret_key.is_development() {
        tracing::warn!(
            app.environment = %config.environment,
            "ANUBIS_SECRET_KEY is unset: secrets at rest are encrypted with the built-in \
             development key, which is public. Set ANUBIS_SECRET_KEY before storing anything \
             real. (environment: {{app.environment}})",
        );
    }

    // An API-only deployment is a legitimate shape, so this is a warning: the
    // frontend may well live behind a CDN. It is still the likeliest reason a
    // fresh production deploy answers every page with a 404.
    if config.spa_dir.is_none() && config.environment.is_production() {
        tracing::warn!(
            app.environment = %config.environment,
            "SPA_DIR is unset: this binary serves the API only and no frontend. Point it at the \
             built frontend (for example SPA_DIR=frontend/dist) unless the SPA is hosted \
             elsewhere. (environment: {{app.environment}})",
        );
    }

    // A rotation half done keeps the old key able to open everything it ever
    // sealed, which is what a rotation exists to end.
    if config.secret_key.has_previous() {
        tracing::warn!(
            "ANUBIS_PREVIOUS_SECRET_KEY is set: a key rotation is in progress. Run `anubis \
             secret rotate` to seal every stored value under ANUBIS_SECRET_KEY, then remove \
             ANUBIS_PREVIOUS_SECRET_KEY.",
        );
    }

    // Stripe and the mail relay are credentials, which may be kept in the
    // database rather than the environment, so whether they are configured is
    // said by `anubis::credentials` once its values are in hand.
}

/// The global tracing subscriber could not be installed.
#[derive(Debug)]
pub struct Error {
    source: Box<dyn std::error::Error + Send + Sync>,
    backtrace: Backtrace,
}

impl Error {
    fn from_source(source: Box<dyn std::error::Error + Send + Sync>) -> Self {
        Self {
            source,
            backtrace: Backtrace::capture(),
        }
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "failed to install the global tracing subscriber (is one already installed?): {}",
            self.source
        )?;
        if self.backtrace.status() == BacktraceStatus::Captured {
            write!(f, "\n{}", self.backtrace)?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::init;
    use crate::config::AppConfig;

    #[test]
    fn init_installs_once_and_rejects_a_second_subscriber() {
        let config = AppConfig::from_lookup(|_name| None).expect("defaults must parse");

        init(&config).expect("first initialization must succeed");

        let error = init(&config).expect_err("second initialization must fail");
        let rendered = error.to_string();
        assert!(rendered.contains("tracing subscriber"), "got: {rendered}");
    }
}
