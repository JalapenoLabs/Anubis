//! Asking a provider whether a stored credential works.
//!
//! A [`Check`] is declared on a [`super::Definition`] and runs on demand (an
//! operator's Verify, or right after a value is replaced) and once a day (see
//! [`super::CheckCredentials`]). It answers a [`Verdict`], and the store
//! records it: when the credential last worked, the provider's words when it
//! refused, and an expiry the provider stated.
//!
//! Four ship with the framework: [`StripeBalance`] reads the account's
//! balance, [`SmtpLogin`] signs in to the relay, [`GitHubRepository`] reads the
//! repository error reports are filed in, picking up the token's expiry from
//! GitHub's answer, and [`TurnstileSecret`] asks Cloudflare whether it
//! accepts the Turnstile secret.

use std::fmt::{self, Debug, Formatter};
use std::pin::Pin;
use std::time::Duration;

use chrono::{DateTime, Utc};
use lettre::{AsyncSmtpTransport, Tokio1Executor};

use super::Credentials;
use super::catalog::REPORTING_GITHUB_REPOSITORY;
use crate::billing::stripe;
use crate::config::StripeConfig;
use crate::reporting::github::{self, Target};
use crate::reporting::turnstile::{SITEVERIFY_URL, Turnstile};
use crate::reporting::{clip, redact};

/// How long a check waits on a relay before calling it unreachable.
///
/// A sign-in is a handful of round trips; anything slower is a relay an
/// operator should hear about rather than a verdict to wait for, since an
/// operator's Verify waits on it.
const SMTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Longest provider message kept in a verdict, which is also what the
/// settings screen shows.
const MESSAGE_LIMIT: usize = 500;

/// What a provider said about a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The provider accepted it, and stated when it expires if it said.
    Working {
        /// The expiry the provider stated, which replaces any typed in.
        expires_at: Option<DateTime<Utc>>,
    },
    /// The provider refused it, in words an operator can act on.
    Refused(String),
    /// No answer: the provider is down, unreachable, rate limiting, or a
    /// credential it is used with is missing. Says nothing about the value,
    /// so nothing is recorded against it.
    Unavailable(String),
}

/// What a [`Check`] returns.
pub type CheckFuture<'a> = Pin<Box<dyn Future<Output = Verdict> + Send + 'a>>;

/// Asks a provider whether a credential's value works.
///
/// `value` is the stored value, opened; `credentials` reads anything it is
/// used with, such as the repository beside a token. A check never fails: an
/// error is a [`Verdict::Unavailable`], because the operator reading it needs
/// a sentence, not a stack.
///
/// ```ignore
/// struct OvhCheck;
///
/// impl Check for OvhCheck {
///     fn check<'a>(&'a self, value: &'a str, _credentials: &'a Credentials) -> CheckFuture<'a> {
///         Box::pin(async move {
///             match ovh::me(value).await {
///                 Ok(_account) => Verdict::Working { expires_at: None },
///                 Err(error) if error.is_unauthorized() => Verdict::Refused(error.to_string()),
///                 Err(error) => Verdict::Unavailable(error.to_string()),
///             }
///         })
///     }
/// }
/// ```
pub trait Check: Send + Sync + 'static {
    /// Asks the provider about `value`.
    fn check<'a>(&'a self, value: &'a str, credentials: &'a Credentials) -> CheckFuture<'a>;
}

/// Reads the Stripe account's balance with the key.
///
/// Sent wherever billing sends its calls (`STRIPE_API_BASE`, Stripe itself by
/// default). A `401` is a revoked or mistyped key and a `403` a restricted key
/// missing the permission; both are refusals.
#[derive(Debug, Clone, Copy, Default)]
pub struct StripeBalance;

impl StripeBalance {
    /// The check the framework declares on `STRIPE_SECRET_KEY`.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl Check for StripeBalance {
    fn check<'a>(&'a self, value: &'a str, credentials: &'a Credentials) -> CheckFuture<'a> {
        Box::pin(async move {
            let config = StripeConfig::new(value, credentials.stripe_api_base(), None);
            let client = stripe::Client::new(&config);
            match client.read_balance().await {
                Ok(()) => Verdict::Working { expires_at: None },
                Err(error) if matches!(error.status(), Some(401 | 403)) => Verdict::Refused(clip(
                    &format!("Stripe refused the key: {}", error.message()),
                    MESSAGE_LIMIT,
                )),
                Err(error) => Verdict::Unavailable(clip(error.message(), MESSAGE_LIMIT)),
            }
        })
    }
}

/// Signs in to the SMTP relay with the URL's credentials, and sends nothing.
///
/// A permanent SMTP reply (the `5xx` a relay answers a bad password with) is a
/// refusal; a connection that fails or times out is unavailable.
#[derive(Debug, Clone, Copy, Default)]
pub struct SmtpLogin;

impl Check for SmtpLogin {
    fn check<'a>(&'a self, value: &'a str, _credentials: &'a Credentials) -> CheckFuture<'a> {
        Box::pin(async move {
            let transport = match AsyncSmtpTransport::<Tokio1Executor>::from_url(value.trim()) {
                Ok(builder) => builder
                    .timeout(Some(SMTP_TIMEOUT))
                    .build::<Tokio1Executor>(),
                Err(error) => {
                    return Verdict::Refused(clip(
                        &format!(
                            "The relay URL could not be read: {}",
                            redact(&error.to_string())
                        ),
                        MESSAGE_LIMIT,
                    ));
                }
            };

            match transport.test_connection().await {
                Ok(true) => Verdict::Working { expires_at: None },
                Ok(false) => Verdict::Unavailable("The relay did not answer.".to_owned()),
                Err(error) if error.is_permanent() => Verdict::Refused(clip(
                    &format!(
                        "The relay refused the sign-in: {}",
                        redact(&error.to_string())
                    ),
                    MESSAGE_LIMIT,
                )),
                Err(error) => Verdict::Unavailable(clip(
                    &format!(
                        "The relay could not be reached: {}",
                        redact(&error.to_string())
                    ),
                    MESSAGE_LIMIT,
                )),
            }
        })
    }
}

/// Reads the repository error reports are filed in, with the token.
///
/// Proves the token reaches `REPORTING_GITHUB_REPOSITORY` and reads its expiry
/// from GitHub's answer, since GitHub states it on every response for a token
/// that has one.
#[derive(Clone)]
pub struct GitHubRepository {
    api_root: String,
}

impl GitHubRepository {
    /// Asks github.com.
    #[must_use]
    pub fn new() -> Self {
        Self::with_api_root(github::API_ROOT)
    }

    /// Asks the API at `api_root` instead, such as GitHub Enterprise or a
    /// test's fake.
    #[must_use]
    pub fn with_api_root(api_root: &str) -> Self {
        Self {
            api_root: api_root.trim_end_matches('/').to_owned(),
        }
    }
}

impl Default for GitHubRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl Debug for GitHubRepository {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubRepository")
            .field("api_root", &self.api_root)
            .finish()
    }
}

impl Check for GitHubRepository {
    fn check<'a>(&'a self, value: &'a str, credentials: &'a Credentials) -> CheckFuture<'a> {
        Box::pin(async move {
            let Some(repository) = credentials.get(REPORTING_GITHUB_REPOSITORY) else {
                return Verdict::Unavailable(format!(
                    "Set {REPORTING_GITHUB_REPOSITORY} to check the token against it."
                ));
            };
            let Ok(target) = Target::new(repository.expose().trim(), value.trim()) else {
                return Verdict::Unavailable(format!(
                    "{REPORTING_GITHUB_REPOSITORY} is not an owner/name."
                ));
            };

            match github::reach_repository(&self.api_root, &target).await {
                Ok(expires_at) => Verdict::Working { expires_at },
                Err(error) if error.is_refused() => {
                    Verdict::Refused(clip(error.message(), MESSAGE_LIMIT))
                }
                Err(error) => Verdict::Unavailable(clip(error.message(), MESSAGE_LIMIT)),
            }
        })
    }
}

/// Asks Cloudflare whether it accepts the Turnstile secret.
///
/// Sends a token Cloudflare can never accept, because its answer about the
/// secret comes first: a good secret is refused for the token, a bad one for
/// itself. See [`crate::reporting::turnstile`].
#[derive(Clone)]
pub struct TurnstileSecret {
    turnstile: Turnstile,
}

impl TurnstileSecret {
    /// Asks Cloudflare itself.
    #[must_use]
    pub fn new() -> Self {
        Self::with_url(SITEVERIFY_URL)
    }

    /// Asks the `siteverify` endpoint at `url` instead, such as a test's fake.
    #[must_use]
    pub fn with_url(url: &str) -> Self {
        Self {
            turnstile: Turnstile::with_url(url),
        }
    }
}

impl Default for TurnstileSecret {
    fn default() -> Self {
        Self::new()
    }
}

impl Debug for TurnstileSecret {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnstileSecret")
            .field("turnstile", &self.turnstile)
            .finish()
    }
}

impl Check for TurnstileSecret {
    fn check<'a>(&'a self, value: &'a str, _credentials: &'a Credentials) -> CheckFuture<'a> {
        Box::pin(async move {
            match self.turnstile.check_secret(value.trim()).await {
                Verdict::Refused(words) => Verdict::Refused(clip(&words, MESSAGE_LIMIT)),
                Verdict::Unavailable(words) => {
                    Verdict::Unavailable(clip(&redact(&words), MESSAGE_LIMIT))
                }
                working @ Verdict::Working { .. } => working,
            }
        })
    }
}
