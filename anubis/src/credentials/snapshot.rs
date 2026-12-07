//! The values a process holds in memory, and what the framework reads from them.
//!
//! A [`Snapshot`] is built whole from the stored rows (or from the environment,
//! for an application without a store) and swapped in whole, so a reader
//! never sees half of a change. Building it is also when the framework's own
//! groups are put together: Stripe's key with its webhook secret, the relay
//! with its sender and DKIM key, each sign-in provider's id with its secret.
//! Each group is parsed by the same rules the environment is held to at boot,
//! once per change rather than once per read, and a group that does not fit
//! together reads as not configured and is listed in [`Snapshot::problems`].

use std::collections::BTreeMap;
use std::fmt::{self, Debug, Formatter};

use zeroize::Zeroizing;

use crate::auth::oauth::{OauthProviderConfig, known_providers};
use crate::config::{self, AppConfig, SmtpConfig, StripeConfig};

/// A credential's value, kept out of `Debug` and cleared from memory when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub(super) fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// The value itself, for the call that needs it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Debug for Secret {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(...)")
    }
}

/// One stored value, as a process holds it.
#[derive(Debug, Clone)]
pub(super) struct Held {
    pub(super) value: Secret,
    pub(super) public: bool,
}

/// Every value a process holds, and the framework's groups built from them.
#[derive(Debug, Default)]
pub(super) struct Snapshot {
    /// Which read of the table this is; a newer read replaces an older one.
    pub(super) generation: u64,
    pub(super) values: BTreeMap<String, Held>,
    pub(super) stripe: Option<StripeConfig>,
    pub(super) smtp: Option<SmtpConfig>,
    pub(super) oauth: Vec<OauthProviderConfig>,
    /// What the framework could not use, in sentences an operator reads.
    pub(super) problems: Vec<String>,
}

impl Snapshot {
    /// The snapshot of `values`, as one generation of the store.
    ///
    /// `problems` arrives holding what loading already found (a value that did
    /// not open) and gains a line for each group that does not fit together.
    /// `stripe_api_base` is the one process setting a group reads.
    pub(super) fn build(
        generation: u64,
        values: BTreeMap<String, Held>,
        stripe_api_base: &str,
        mut problems: Vec<String>,
    ) -> Self {
        let lookup = |name: &str| -> Option<String> {
            if let Some(held) = values.get(name) {
                return Some(held.value.expose().to_owned());
            }
            (name == config::STRIPE_API_BASE_VAR).then(|| stripe_api_base.to_owned())
        };

        let stripe = config::stripe_config(&lookup).unwrap_or_else(|error| {
            problems.push(error.message().to_owned());
            None
        });
        let smtp = config::smtp_config(&lookup).unwrap_or_else(|error| {
            problems.push(error.message().to_owned());
            if !config::DKIM_VARS.contains(&error.variable()) {
                return None;
            }
            // Signing is what does not fit together, not the relay: send
            // unsigned rather than not at all, while an operator stores one
            // DKIM value after another or fixes the one that is wrong.
            let unsigned =
                |name: &str| (!config::DKIM_VARS.contains(&name)).then(|| lookup(name))?;
            config::smtp_config(&unsigned).ok().flatten()
        });

        // Provider by provider, so one half-configured provider is the only
        // one switched off.
        let mut oauth = Vec::new();
        for provider in known_providers() {
            let names = [
                provider.client_id_var,
                provider.client_secret_var,
                provider.issuer_var,
            ];
            let only_this = |name: &str| names.contains(&name).then(|| lookup(name))?;
            match config::oauth_providers(&only_this) {
                Ok(configured) => oauth.extend(configured),
                Err(error) => problems.push(error.message().to_owned()),
            }
        }

        Self {
            generation,
            values,
            stripe,
            smtp,
            oauth,
            problems,
        }
    }

    /// The values the environment configured, for an application without a store.
    ///
    /// The groups are the configuration's own, already validated at boot, and
    /// the values are listed by name beside them so a lookup reads the same
    /// thing either way.
    pub(super) fn environment(config: &AppConfig) -> Self {
        let mut values = BTreeMap::new();
        let mut hold = |name: &str, value: &str| {
            values.insert(
                name.to_owned(),
                Held {
                    value: Secret::new(value.to_owned()),
                    public: false,
                },
            );
        };

        if let Some(stripe) = &config.stripe {
            hold(config::STRIPE_SECRET_KEY_VAR, stripe.secret_key());
            if let Some(secret) = stripe.webhook_secret() {
                hold(config::STRIPE_WEBHOOK_SECRET_VAR, secret);
            }
        }
        if let Some(smtp) = &config.smtp {
            hold(config::SMTP_URL_VAR, smtp.url());
            hold(config::MAIL_FROM_VAR, smtp.from());
            if let Some(dkim) = smtp.dkim() {
                hold(config::DKIM_PRIVATE_KEY_VAR, dkim.private_key());
                hold(config::DKIM_SELECTOR_VAR, dkim.selector());
                hold(config::DKIM_DOMAIN_VAR, dkim.domain());
            }
        }
        for provider in &config.oauth {
            let registry = provider.provider();
            hold(registry.client_id_var, provider.client_id());
            hold(registry.client_secret_var, provider.client_secret());
            hold(registry.issuer_var, provider.issuer());
        }

        Self {
            generation: 0,
            values,
            stripe: config.stripe.clone(),
            smtp: config.smtp.clone(),
            oauth: config.oauth.clone(),
            problems: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Held, Secret, Snapshot};

    fn held(value: &str) -> Held {
        Held {
            value: Secret::new(value.to_owned()),
            public: false,
        }
    }

    #[test]
    fn a_secret_never_prints_its_value() {
        let secret = Secret::new("sk_test_never_printed".to_owned());
        let rendered = format!("{secret:?}");

        assert_eq!(rendered, "Secret(...)");
        assert_eq!(secret.expose(), "sk_test_never_printed");
    }

    #[test]
    fn groups_are_built_from_the_values_by_the_environments_rules() {
        let values = BTreeMap::from([
            ("STRIPE_SECRET_KEY".to_owned(), held("sk_test_generated")),
            (
                "SMTP_URL".to_owned(),
                held("smtps://user:generated@smtp.example.com:465"),
            ),
            ("MAIL_FROM".to_owned(), held("Acme <no-reply@acme.example>")),
        ]);

        let snapshot = Snapshot::build(4, values, "http://127.0.0.1:9", Vec::new());

        let stripe = snapshot.stripe.expect("a key alone configures Stripe");
        assert_eq!(stripe.secret_key(), "sk_test_generated");
        assert_eq!(stripe.api_base(), "http://127.0.0.1:9");
        assert_eq!(stripe.webhook_secret(), None);
        let smtp = snapshot.smtp.expect("a relay and a sender configure email");
        assert_eq!(smtp.from(), "Acme <no-reply@acme.example>");
        assert!(snapshot.problems.is_empty(), "{:?}", snapshot.problems);
    }

    #[test]
    fn signing_that_does_not_fit_together_sends_unsigned_rather_than_not_at_all() {
        let key = include_str!("../../tests/support/dkim_test_key.pem");
        let values = BTreeMap::from([
            (
                "SMTP_URL".to_owned(),
                held("smtps://user:generated@smtp.example.com:465"),
            ),
            ("MAIL_FROM".to_owned(), held("Acme <no-reply@acme.example>")),
            ("DKIM_PRIVATE_KEY".to_owned(), held(key)),
        ]);

        let snapshot = Snapshot::build(1, values, "https://api.stripe.com", Vec::new());

        let smtp = snapshot.smtp.expect("the relay still delivers");
        assert!(
            smtp.dkim().is_none(),
            "unsigned until the selector is stored"
        );
        assert_eq!(snapshot.problems.len(), 1, "{:?}", snapshot.problems);
        assert!(
            snapshot.problems[0].contains("DKIM_SELECTOR"),
            "{:?}",
            snapshot.problems
        );
    }

    #[test]
    fn a_half_configured_provider_is_the_only_one_switched_off() {
        let values = BTreeMap::from([(
            "GOOGLE_OAUTH_CLIENT_ID".to_owned(),
            held("generated.apps.example"),
        )]);

        let snapshot = Snapshot::build(1, values, "https://api.stripe.com", Vec::new());

        assert!(snapshot.oauth.is_empty());
        assert_eq!(snapshot.problems.len(), 1, "{:?}", snapshot.problems);
        assert!(
            snapshot.problems[0].contains("GOOGLE_OAUTH_CLIENT_SECRET"),
            "{:?}",
            snapshot.problems
        );
    }

    #[test]
    fn a_group_that_does_not_fit_together_is_unconfigured_and_said_so() {
        let values = BTreeMap::from([
            (
                "SMTP_URL".to_owned(),
                held("smtps://user:generated@smtp.example.com:465"),
            ),
            ("STRIPE_WEBHOOK_SECRET".to_owned(), held("whsec_generated")),
        ]);

        let snapshot = Snapshot::build(1, values, "https://api.stripe.com", Vec::new());

        assert!(
            snapshot.smtp.is_none(),
            "a relay without a sender sends nothing"
        );
        assert!(
            snapshot.stripe.is_none(),
            "a webhook secret without a key reads nothing"
        );
        assert_eq!(snapshot.problems.len(), 2, "{:?}", snapshot.problems);
        assert!(
            snapshot
                .problems
                .iter()
                .all(|problem| !problem.contains("generated")),
            "a problem never quotes a value: {:?}",
            snapshot.problems
        );
    }
}
