//! The GitHub token error reports are filed with, read from the store.
//!
//! [`Credentials`] is a [`github::Credentials`]: hand it to
//! [`github::GitHub::new`] and every filing reads `REPORTING_GITHUB_TOKEN`
//! and `REPORTING_GITHUB_REPOSITORY` as they stand at that moment, and every
//! answer GitHub gives is recorded against the token. A refusal is what tells
//! operators the token stopped working, the first time it happens, exactly as
//! a failed daily check would.
//!
//! ```ignore
//! let tracker = anubis::reporting::github::GitHub::new(Arc::new(credentials.clone()));
//! ```

use super::catalog::{REPORTING_GITHUB_REPOSITORY, REPORTING_GITHUB_TOKEN};
use super::{Credentials, Verdict};
use crate::reporting::TrackerError;
use crate::reporting::github::{self, CredentialsFuture, Target, Usage};

impl github::Credentials for Credentials {
    fn target(&self) -> CredentialsFuture<'_, Result<Option<Target>, TrackerError>> {
        Box::pin(async move {
            let (Some(repository), Some(token)) = (
                self.get(REPORTING_GITHUB_REPOSITORY),
                self.get(REPORTING_GITHUB_TOKEN),
            ) else {
                return Ok(None);
            };

            Target::new(repository.expose().trim(), token.expose().trim())
                .map(Some)
                .map_err(|_invalid| {
                    TrackerError::refused(format!(
                        "{REPORTING_GITHUB_REPOSITORY} is not an owner/name repository."
                    ))
                })
        })
    }

    fn record<'a>(&'a self, target: &'a Target, usage: Usage<'a>) -> CredentialsFuture<'a, ()> {
        Box::pin(async move {
            if !self.is_stored() {
                // The environment's token has no screen to report to, the
                // same as `github::Fixed`.
                return;
            }
            let verdict = match usage {
                Usage::Accepted => Verdict::Working { expires_at: None },
                Usage::Refused(reason) => Verdict::Refused(reason.to_owned()),
            };
            // Must not fail the filing it describes: a bookkeeping write that
            // cannot be made is logged and the filing goes on.
            let recorded =
                Credentials::record(self, REPORTING_GITHUB_TOKEN, target.token(), &verdict).await;
            if let Err(error) = recorded {
                tracing::warn!(
                    error.message = %error,
                    "how GitHub answered could not be recorded against the token: \
                     {{error.message}}",
                );
            }
        })
    }
}
