//! Cloudflare Turnstile: telling a person from a script on a form anyone can send.
//!
//! A feedback form open to people who are not signed in is a form open to
//! every script on the internet, and each report it accepts becomes a row, an
//! issue, and a post to the staff channels. The page shows Cloudflare's
//! widget, which hands the browser a token, and the server asks Cloudflare's
//! `siteverify` whether that token is real before accepting anything.
//!
//! The secret it asks with is the credential `TURNSTILE_SECRET_KEY`, read from
//! the [`Credentials`] at every call, so a replaced key takes effect at once.
//! The widget's site key is the public setting `TURNSTILE_SITE_KEY`, which
//! browsers read from `/platform/public-settings`.
//!
//! # Failing closed
//!
//! Every answer that is not a yes refuses the report: no secret stored, a
//! secret Cloudflare refuses, Cloudflare unreachable. A signed-in report never
//! comes here, so the only thing lost while Turnstile is down is the form for
//! strangers.
//!
//! # What it tells the credentials
//!
//! A secret Cloudflare refuses (`invalid-input-secret`) is recorded against
//! `TURNSTILE_SECRET_KEY`, which warns operators the first time, and every
//! answer that proves the secret works clears that again, exactly as the
//! GitHub token is recorded when a filing uses it.

use std::fmt::{self, Debug, Formatter};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use crate::credentials::{Credentials, TURNSTILE_SECRET_KEY, Verdict};

/// Where Cloudflare answers whether a widget's token is real.
pub const SITEVERIFY_URL: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

/// How long one verification may take.
///
/// A person is waiting on the form while this runs. Cloudflare answers in
/// well under a second; past this it is down, and the form says so.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The token a credential check sends, which Cloudflare can never accept.
///
/// What the check wants is the answer about the secret, which Cloudflare gives
/// before it looks at the token: a good secret is refused for its token
/// (`invalid-input-response`), a bad one for itself (`invalid-input-secret`).
const CHECK_TOKEN: &str = "anubis-credential-check";

/// Why a token was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// No secret is stored, so nothing can be verified.
    Unconfigured,
    /// Cloudflare looked at the token and said no: forged, expired, or spent.
    Failed,
    /// Cloudflare could not be asked, or refused the secret itself. Says
    /// nothing about the person, who may try again later.
    Unavailable,
}

/// What Cloudflare answers `siteverify` with.
#[derive(Debug, Deserialize)]
struct Answer {
    success: bool,
    #[serde(default, rename = "error-codes")]
    error_codes: Vec<String>,
}

impl Answer {
    /// Whether Cloudflare refused the secret, rather than the token.
    fn refuses_the_secret(&self) -> bool {
        self.error_codes.iter().any(|code| {
            matches!(
                code.as_str(),
                "invalid-input-secret" | "missing-input-secret"
            )
        })
    }

    /// Whether Cloudflare refused the token itself.
    fn refuses_the_token(&self) -> bool {
        self.error_codes.iter().any(|code| {
            matches!(
                code.as_str(),
                "invalid-input-response" | "missing-input-response" | "timeout-or-duplicate"
            )
        })
    }

    /// The codes, for a sentence an operator reads.
    fn codes(&self) -> String {
        if self.error_codes.is_empty() {
            return "no error code".to_owned();
        }
        self.error_codes.join(", ")
    }
}

/// Asks Cloudflare whether a widget's token is real. Cheap to clone.
#[derive(Clone)]
pub struct Turnstile {
    client: reqwest::Client,
    url: Arc<str>,
}

impl Turnstile {
    /// Asks Cloudflare itself.
    #[must_use]
    pub fn new() -> Self {
        Self::with_url(SITEVERIFY_URL)
    }

    /// Asks the `siteverify` endpoint at `url` instead, such as a test's fake.
    ///
    /// # Panics
    /// Panics when the HTTP client cannot be built, which means the TLS
    /// backend could not initialize: a broken build, not a runtime condition.
    #[must_use]
    pub fn with_url(url: &str) -> Self {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .expect("the Turnstile client must build");

        Self {
            client,
            url: Arc::from(url),
        }
    }

    /// Verifies `token`, which the widget gave the browser at `remote_ip`.
    ///
    /// # Errors
    /// A [`Refusal`] for every answer but yes; see the module docs.
    pub(crate) async fn verify(
        &self,
        credentials: &Credentials,
        token: &str,
        remote_ip: Option<IpAddr>,
    ) -> Result<(), Refusal> {
        let Some(secret) = credentials.get(TURNSTILE_SECRET_KEY) else {
            tracing::debug!(
                "a report from someone not signed in was refused: no Turnstile secret is stored",
            );
            return Err(Refusal::Unconfigured);
        };

        let answer = match self.ask(secret.expose(), token, remote_ip).await {
            Ok(answer) => answer,
            Err(reason) => {
                tracing::warn!(
                    error.message = %reason,
                    "Turnstile could not verify a report's token: {{error.message}}",
                );
                return Err(Refusal::Unavailable);
            }
        };

        if answer.refuses_the_secret() {
            let reason = format!(
                "Cloudflare refused the Turnstile secret key ({}). Copy it again from the \
                 widget's settings in the Cloudflare dashboard.",
                answer.codes()
            );
            record(credentials, secret.expose(), &Verdict::Refused(reason)).await;
            return Err(Refusal::Unavailable);
        }

        // Cloudflare got as far as the token, so the secret works.
        record(
            credentials,
            secret.expose(),
            &Verdict::Working { expires_at: None },
        )
        .await;

        if answer.success {
            return Ok(());
        }
        if answer.refuses_the_token() {
            tracing::debug!(
                turnstile.codes = %answer.codes(),
                "a report's Turnstile token was refused: {{turnstile.codes}}",
            );
            return Err(Refusal::Failed);
        }

        tracing::warn!(
            turnstile.codes = %answer.codes(),
            "Turnstile could not verify a report's token: {{turnstile.codes}}",
        );
        Err(Refusal::Unavailable)
    }

    /// Asks whether `secret` is one Cloudflare accepts, for the credential check.
    pub(crate) async fn check_secret(&self, secret: &str) -> Verdict {
        match self.ask(secret, CHECK_TOKEN, None).await {
            Ok(answer) if answer.refuses_the_secret() => Verdict::Refused(format!(
                "Cloudflare refused the secret key ({}).",
                answer.codes()
            )),
            // Cloudflare's test secrets accept every token, so a yes proves
            // the secret as well as a refused token does.
            Ok(answer) if answer.success || answer.refuses_the_token() => {
                Verdict::Working { expires_at: None }
            }
            Ok(answer) => Verdict::Unavailable(format!(
                "Cloudflare did not say whether the key works ({}).",
                answer.codes()
            )),
            Err(reason) => Verdict::Unavailable(reason),
        }
    }

    /// Sends one `siteverify` request.
    async fn ask(
        &self,
        secret: &str,
        token: &str,
        remote_ip: Option<IpAddr>,
    ) -> Result<Answer, String> {
        let remote_ip = remote_ip.map(|address| address.to_string());
        let mut form = vec![("secret", secret), ("response", token)];
        if let Some(address) = remote_ip.as_deref() {
            form.push(("remoteip", address));
        }

        let response = self
            .client
            .post(self.url.as_ref())
            .form(&form)
            .send()
            .await
            .map_err(|error| format!("Cloudflare could not be reached: {}", error.without_url()))?;

        let status = response.status();
        if !status.is_success() {
            return Err(format!(
                "Cloudflare answered {} to siteverify",
                status.as_u16()
            ));
        }

        let bytes = response.bytes().await.map_err(|error| {
            format!(
                "Cloudflare's siteverify answer could not be read: {}",
                error.without_url()
            )
        })?;
        serde_json::from_slice::<Answer>(&bytes).map_err(|error| {
            format!("Cloudflare answered siteverify with unreadable JSON: {error}")
        })
    }
}

impl Default for Turnstile {
    fn default() -> Self {
        Self::new()
    }
}

impl Debug for Turnstile {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Turnstile")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// Records how the secret fared, never failing the report it describes.
async fn record(credentials: &Credentials, secret: &str, verdict: &Verdict) {
    if !credentials.is_stored() {
        // The environment's values have no screen to report to.
        return;
    }
    if let Err(error) = credentials
        .record(TURNSTILE_SECRET_KEY, secret, verdict)
        .await
    {
        tracing::warn!(
            error.message = %error,
            "how Cloudflare answered could not be recorded against the Turnstile secret: \
             {{error.message}}",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::Answer;

    fn answer(success: bool, codes: &[&str]) -> Answer {
        Answer {
            success,
            error_codes: codes.iter().map(|code| (*code).to_owned()).collect(),
        }
    }

    #[test]
    fn a_refused_secret_is_told_from_a_refused_token() {
        let secret = answer(false, &["invalid-input-secret"]);
        assert!(secret.refuses_the_secret());
        assert!(!secret.refuses_the_token());

        for code in [
            "invalid-input-response",
            "missing-input-response",
            "timeout-or-duplicate",
        ] {
            let token = answer(false, &[code]);
            assert!(token.refuses_the_token(), "{code}");
            assert!(!token.refuses_the_secret(), "{code}");
        }

        let outage = answer(false, &["internal-error"]);
        assert!(!outage.refuses_the_token() && !outage.refuses_the_secret());
        assert_eq!(outage.codes(), "internal-error");
        assert_eq!(answer(false, &[]).codes(), "no error code");
    }
}
