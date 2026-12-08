//! What the store holds: the declared credentials, the framework's and the application's.
//!
//! A [`Definition`] names one credential the way an environment variable is
//! named, says whether it is a [`Kind::Secret`] or a setting, groups and labels
//! it for the settings screen, and may carry a validator for what an operator
//! types and a [`Check`] that asks the provider whether the stored value works.
//! A [`Catalog`] is the ordered list of them: [`Catalog::framework`] declares
//! the framework's own, and an application adds its own with
//! [`Catalog::define`].

use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;

use super::check::{Check, GitHubRepository, SmtpLogin, StripeBalance, TurnstileSecret};
use crate::auth::oauth::known_providers;
use crate::config;

/// The Stripe secret key billing calls Stripe with.
pub const STRIPE_SECRET_KEY: &str = config::STRIPE_SECRET_KEY_VAR;

/// The secret Stripe signs billing events with.
pub const STRIPE_WEBHOOK_SECRET: &str = config::STRIPE_WEBHOOK_SECRET_VAR;

/// The SMTP relay outgoing email is delivered through, credentials included.
pub const SMTP_URL: &str = config::SMTP_URL_VAR;

/// The sender every outgoing email carries.
pub const MAIL_FROM: &str = config::MAIL_FROM_VAR;

/// The key that signs outgoing email, for a relay that does not sign.
pub const DKIM_PRIVATE_KEY: &str = config::DKIM_PRIVATE_KEY_VAR;

/// The DNS name the DKIM key is published under.
pub const DKIM_SELECTOR: &str = config::DKIM_SELECTOR_VAR;

/// The domain a DKIM signature claims responsibility for.
pub const DKIM_DOMAIN: &str = config::DKIM_DOMAIN_VAR;

/// The token [`crate::reporting::github::GitHub`] files issues with.
pub const REPORTING_GITHUB_TOKEN: &str = "REPORTING_GITHUB_TOKEN";

/// The `owner/name` repository error reports are filed in.
pub const REPORTING_GITHUB_REPOSITORY: &str = "REPORTING_GITHUB_REPOSITORY";

/// The Cloudflare Turnstile widget's site key, which browsers render it with.
pub const TURNSTILE_SITE_KEY: &str = "TURNSTILE_SITE_KEY";

/// The secret a report from someone not signed in is verified with.
pub const TURNSTILE_SECRET_KEY: &str = "TURNSTILE_SECRET_KEY";

/// The longest a credential's name may be, which the table also enforces.
const MAX_NAME_LENGTH: usize = 128;

/// Whether a credential is a secret, or a setting anybody operating it may read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Sealed at rest and never handed back once stored: it is replaced, not
    /// read. Every key, token, password, and signing secret.
    Secret,
    /// Stored as written and shown to operators, such as a sender address or
    /// an OAuth client id.
    Setting,
    /// A setting browsers are served too, such as an analytics id or a
    /// Turnstile site key. Never a secret.
    PublicSetting,
}

impl Kind {
    /// The kind's wire spelling: `secret`, `setting`, or `public_setting`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::Setting => "setting",
            Self::PublicSetting => "public_setting",
        }
    }

    /// Whether the value is sealed at rest.
    #[must_use]
    pub fn is_secret(self) -> bool {
        self == Self::Secret
    }
}

/// What an operator typed, refused before anything is stored.
type Validator = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// One credential the store knows: its name, its kind, and how it is checked.
///
/// The name is spelled like an environment variable (`OVH_APPLICATION_SECRET`)
/// because the framework's own credentials are exactly the variables they
/// replace, and a value still in the environment seeds the credential of the
/// same name once; see [`super::Credentials`].
#[derive(Clone)]
pub struct Definition {
    name: String,
    kind: Kind,
    group: String,
    label: String,
    validator: Option<Validator>,
    check: Option<Arc<dyn Check>>,
}

impl Definition {
    /// A secret: sealed at rest, never read back.
    ///
    /// `group` and `label` are how the settings screen shows it, such as
    /// `"Stripe"` and `"Secret key"`.
    ///
    /// # Panics
    /// Panics when `name` is not an environment variable's name (an uppercase
    /// letter, then uppercase letters, digits, and underscores, at most 128),
    /// which is a mistake in the code declaring it.
    #[must_use]
    pub fn secret(
        name: impl Into<String>,
        group: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self::new(name.into(), Kind::Secret, group.into(), label.into())
    }

    /// A setting: stored as written and shown to operators.
    ///
    /// # Panics
    /// Panics on a malformed `name`, as [`Definition::secret`] does.
    #[must_use]
    pub fn setting(
        name: impl Into<String>,
        group: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self::new(name.into(), Kind::Setting, group.into(), label.into())
    }

    /// A setting that is also served to browsers.
    ///
    /// # Panics
    /// Panics on a malformed `name`, as [`Definition::secret`] does.
    #[must_use]
    pub fn public_setting(
        name: impl Into<String>,
        group: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self::new(name.into(), Kind::PublicSetting, group.into(), label.into())
    }

    fn new(name: String, kind: Kind, group: String, label: String) -> Self {
        assert!(
            is_name(&name),
            "a credential's name is spelled like an environment variable, got {name:?}"
        );
        Self {
            name,
            kind,
            group,
            label,
            validator: None,
            check: None,
        }
    }

    /// Refuses a value `validator` rejects, before anything is stored.
    ///
    /// The validator answers the sentence an operator reads, and never quotes
    /// the value back: for a secret, the value is the thing to keep out of
    /// responses.
    #[must_use]
    pub fn validate(
        mut self,
        validator: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.validator = Some(Arc::new(validator));
        self
    }

    /// Asks the provider whether the stored value works, on demand and daily.
    #[must_use]
    pub fn check(mut self, check: impl Check) -> Self {
        self.check = Some(Arc::new(check));
        self
    }

    /// The credential's name, e.g. `STRIPE_SECRET_KEY`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether it is a secret or a setting.
    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The heading the settings screen files it under, e.g. `Stripe`.
    #[must_use]
    pub fn group(&self) -> &str {
        &self.group
    }

    /// What the settings screen calls it, e.g. `Secret key`.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Whether a check is declared, so operators can ask for one.
    #[must_use]
    pub fn is_checkable(&self) -> bool {
        self.check.is_some()
    }

    pub(super) fn checker(&self) -> Option<&Arc<dyn Check>> {
        self.check.as_ref()
    }

    /// Runs the validator, when one is declared.
    pub(super) fn validated(&self, value: &str) -> Result<(), String> {
        if value.trim().is_empty() {
            return Err("A value is required.".to_owned());
        }
        match &self.validator {
            Some(validator) => validator(value),
            None => Ok(()),
        }
    }
}

impl Debug for Definition {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Definition")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("group", &self.group)
            .field("label", &self.label)
            .field("checkable", &self.check.is_some())
            .finish_non_exhaustive()
    }
}

/// Every credential the store knows, in the order the settings screen lists them.
///
/// ```
/// use anubis::credentials::{Catalog, Definition};
///
/// let catalog = Catalog::framework().define(
///     Definition::secret("OVH_APPLICATION_SECRET", "OVH", "Application secret"),
/// );
/// assert!(catalog.get("STRIPE_SECRET_KEY").is_some());
/// assert!(catalog.get("OVH_APPLICATION_SECRET").is_some());
/// ```
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    definitions: Vec<Definition>,
}

impl Catalog {
    /// An empty catalog, for an application that declares everything itself.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The framework's own credentials.
    ///
    /// Stripe's two secrets, the SMTP relay and its sender, the DKIM signing
    /// trio, each known sign-in provider's client, the GitHub token and
    /// repository error reports are filed with, and the Cloudflare Turnstile
    /// keys a report from someone not signed in is verified with. Stripe's
    /// key, the relay, the GitHub token, and the Turnstile secret each carry a
    /// check.
    #[must_use]
    pub fn framework() -> Self {
        let mut catalog = Self::new()
            .define(
                Definition::secret(STRIPE_SECRET_KEY, "Stripe", "Secret key")
                    .validate(stripe_secret_key)
                    .check(StripeBalance::new()),
            )
            .define(
                Definition::secret(STRIPE_WEBHOOK_SECRET, "Stripe", "Webhook signing secret")
                    .validate(stripe_webhook_secret),
            )
            .define(
                Definition::secret(SMTP_URL, "Email", "SMTP relay URL")
                    .validate(smtp_url)
                    .check(SmtpLogin),
            )
            .define(Definition::setting(MAIL_FROM, "Email", "Sender").validate(mail_from))
            .define(
                Definition::secret(DKIM_PRIVATE_KEY, "Email", "DKIM signing key")
                    .validate(dkim_private_key),
            )
            .define(Definition::setting(DKIM_SELECTOR, "Email", "DKIM selector").validate(dns_name))
            .define(Definition::setting(DKIM_DOMAIN, "Email", "DKIM domain").validate(dns_name));

        for provider in known_providers() {
            let group = format!("{} sign-in", provider.display_name);
            catalog = catalog
                .define(Definition::setting(
                    provider.client_id_var,
                    group.as_str(),
                    "Client ID",
                ))
                .define(Definition::secret(
                    provider.client_secret_var,
                    group.as_str(),
                    "Client secret",
                ))
                .define(Definition::setting(provider.issuer_var, group, "Issuer").validate(issuer));
        }

        catalog
            .define(
                Definition::setting(
                    REPORTING_GITHUB_REPOSITORY,
                    "Error reports",
                    "GitHub repository",
                )
                .validate(repository),
            )
            .define(
                Definition::secret(REPORTING_GITHUB_TOKEN, "Error reports", "GitHub token")
                    .check(GitHubRepository::new()),
            )
            .define(Definition::public_setting(
                TURNSTILE_SITE_KEY,
                "Turnstile",
                "Site key",
            ))
            .define(
                Definition::secret(TURNSTILE_SECRET_KEY, "Turnstile", "Secret key")
                    .check(TurnstileSecret::new()),
            )
    }

    /// Adds `definition` after everything declared so far.
    ///
    /// # Panics
    /// Panics when a definition of the same name exists, which is a mistake in
    /// the code declaring them. To change how a framework credential is
    /// checked, use [`Catalog::with_check`].
    #[must_use]
    pub fn define(mut self, definition: Definition) -> Self {
        assert!(
            self.get(definition.name()).is_none(),
            "the credential {:?} is declared twice",
            definition.name()
        );
        self.definitions.push(definition);
        self
    }

    /// Replaces how the declared credential `name` is checked.
    ///
    /// For a provider reached somewhere other than its public address, such as
    /// GitHub Enterprise, and for tests pointing a check at a fake.
    ///
    /// # Panics
    /// Panics when no credential named `name` is declared.
    #[must_use]
    pub fn with_check(mut self, name: &str, check: impl Check) -> Self {
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.name == name)
            .unwrap_or_else(|| panic!("no credential named {name:?} is declared"));
        definition.check = Some(Arc::new(check));
        self
    }

    /// The definition named `name`, when it is declared.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Definition> {
        self.definitions
            .iter()
            .find(|definition| definition.name == name)
    }

    /// Every definition, in declaration order.
    pub fn iter(&self) -> impl Iterator<Item = &Definition> {
        self.definitions.iter()
    }
}

/// Whether `name` is spelled like an environment variable, which every
/// credential's name is.
#[must_use]
pub fn is_name(name: &str) -> bool {
    let mut characters = name.chars();
    let starts_with_letter = characters
        .next()
        .is_some_and(|first| first.is_ascii_uppercase());
    starts_with_letter
        && name.len() <= MAX_NAME_LENGTH
        && characters.all(|character| {
            character.is_ascii_uppercase() || character.is_ascii_digit() || character == '_'
        })
}

fn stripe_secret_key(value: &str) -> Result<(), String> {
    let value = value.trim();
    if value.starts_with("sk_") || value.starts_with("rk_") {
        return Ok(());
    }
    Err("A Stripe secret key starts with sk_, or rk_ for a restricted key.".to_owned())
}

fn stripe_webhook_secret(value: &str) -> Result<(), String> {
    let value = value.trim();
    let is_api_key = ["sk_", "rk_", "pk_"]
        .iter()
        .any(|prefix| value.starts_with(prefix));
    if is_api_key {
        // Signing with an API key would verify nothing and refuse every event.
        return Err(
            "That is an API key. The webhook signing secret is on the endpoint's page in the \
             Stripe dashboard, and starts with whsec_."
                .to_owned(),
        );
    }
    Ok(())
}

fn smtp_url(value: &str) -> Result<(), String> {
    let value = value.trim();
    let is_smtp = value.starts_with("smtp://") || value.starts_with("smtps://");
    if is_smtp && url::Url::parse(value).is_ok() {
        return Ok(());
    }
    Err("An SMTP relay URL starts with smtps:// or smtp://, e.g. \
         smtps://user:password@smtp.example.com:465."
        .to_owned())
}

fn mail_from(value: &str) -> Result<(), String> {
    if crate::mail::address_domain(value.trim()).is_some() {
        return Ok(());
    }
    Err("The sender is an email address, e.g. Acme <no-reply@acme.com>.".to_owned())
}

fn dkim_private_key(value: &str) -> Result<(), String> {
    let key = config::unescape_newlines(value);
    if crate::mail::is_valid_signing_key(key.trim()) {
        return Ok(());
    }
    Err(
        "A DKIM key is a PKCS#1 RSA key in PEM form, or the base64 seed of an ed25519 key."
            .to_owned(),
    )
}

fn dns_name(value: &str) -> Result<(), String> {
    if config::is_dns_name(value.trim()) {
        return Ok(());
    }
    Err("This is a DNS name, such as mail or mail.example.com.".to_owned())
}

fn issuer(value: &str) -> Result<(), String> {
    let parsed = url::Url::parse(value.trim()).ok();
    let is_issuer = parsed.is_some_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.query().is_none()
            && url.fragment().is_none()
    });
    if is_issuer {
        return Ok(());
    }
    Err("An issuer is an https URL with no query string or fragment.".to_owned())
}

fn repository(value: &str) -> Result<(), String> {
    if crate::reporting::github::is_repository(value.trim()) {
        return Ok(());
    }
    Err("A repository is named as owner/name.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::{Catalog, Definition, Kind, is_name};

    #[test]
    fn names_are_spelled_like_environment_variables() {
        for name in ["STRIPE_SECRET_KEY", "A", "OVH_APP_2", &"X".repeat(128)] {
            assert!(is_name(name), "{name} must be a name");
        }
        for name in [
            "",
            "stripe",
            "1STRIPE",
            "_STRIPE",
            "STRIPE-KEY",
            "STRIPE KEY",
            &"X".repeat(129),
        ] {
            assert!(!is_name(name), "{name:?} must not be a name");
        }
    }

    #[test]
    fn the_framework_declares_its_credentials_in_screen_order() {
        let catalog = Catalog::framework();
        let names: Vec<&str> = catalog.iter().map(Definition::name).collect();

        assert_eq!(
            names,
            [
                "STRIPE_SECRET_KEY",
                "STRIPE_WEBHOOK_SECRET",
                "SMTP_URL",
                "MAIL_FROM",
                "DKIM_PRIVATE_KEY",
                "DKIM_SELECTOR",
                "DKIM_DOMAIN",
                "GOOGLE_OAUTH_CLIENT_ID",
                "GOOGLE_OAUTH_CLIENT_SECRET",
                "GOOGLE_OAUTH_ISSUER",
                "REPORTING_GITHUB_REPOSITORY",
                "REPORTING_GITHUB_TOKEN",
                "TURNSTILE_SITE_KEY",
                "TURNSTILE_SECRET_KEY",
            ]
        );
        let secrets: Vec<&str> = catalog
            .iter()
            .filter(|definition| definition.kind() == Kind::Secret)
            .map(Definition::name)
            .collect();
        assert_eq!(
            secrets,
            [
                "STRIPE_SECRET_KEY",
                "STRIPE_WEBHOOK_SECRET",
                "SMTP_URL",
                "DKIM_PRIVATE_KEY",
                "GOOGLE_OAUTH_CLIENT_SECRET",
                "REPORTING_GITHUB_TOKEN",
                "TURNSTILE_SECRET_KEY",
            ]
        );
        assert_eq!(
            catalog.get("TURNSTILE_SITE_KEY").map(Definition::kind),
            Some(Kind::PublicSetting),
            "browsers render the widget with the site key, so it is served to them",
        );
    }

    #[test]
    fn validators_refuse_values_that_cannot_work_without_quoting_them() {
        let catalog = Catalog::framework();
        let refusals = [
            ("STRIPE_SECRET_KEY", "pk_live_publishable"),
            ("STRIPE_WEBHOOK_SECRET", "sk_live_pasted_by_mistake"),
            ("SMTP_URL", "https://user:hunter2@smtp.example.com"),
            ("MAIL_FROM", "someone at acme"),
            ("DKIM_PRIVATE_KEY", "-----BEGIN RSA PRIVATE KEY-----\nnope"),
            ("DKIM_SELECTOR", "mail selector"),
            (
                "GOOGLE_OAUTH_ISSUER",
                "https://accounts.example.com/?tenant=1",
            ),
            ("REPORTING_GITHUB_REPOSITORY", "../../user"),
            ("REPORTING_GITHUB_TOKEN", "   "),
        ];
        for (name, value) in refusals {
            let definition = catalog.get(name).expect("declared");
            let refusal = definition
                .validated(value)
                .expect_err(&format!("{name} must refuse {value:?}"));
            // A blank value has nothing to quote.
            let quoted = !value.trim().is_empty() && refusal.contains(value.trim());
            assert!(!quoted, "{name} quoted the value: {refusal}");
        }

        let acceptances = [
            ("STRIPE_SECRET_KEY", "sk_test_generated"),
            ("STRIPE_WEBHOOK_SECRET", "whsec_generated"),
            ("SMTP_URL", "smtps://apikey:generated@smtp.example.com:465"),
            ("MAIL_FROM", "Acme <no-reply@acme.example>"),
            ("DKIM_DOMAIN", "acme.example"),
            ("GOOGLE_OAUTH_ISSUER", "https://accounts.google.com"),
            ("REPORTING_GITHUB_REPOSITORY", "acme/app"),
        ];
        for (name, value) in acceptances {
            let definition = catalog.get(name).expect("declared");
            definition
                .validated(value)
                .unwrap_or_else(|refusal| panic!("{name} must accept {value:?}: {refusal}"));
        }
    }

    #[test]
    #[should_panic(expected = "declared twice")]
    fn a_name_is_declared_once() {
        let _catalog =
            Catalog::framework().define(Definition::secret("STRIPE_SECRET_KEY", "Mine", "Key"));
    }

    #[test]
    #[should_panic(expected = "spelled like an environment variable")]
    fn a_malformed_name_is_a_programming_mistake() {
        let _definition = Definition::secret("stripe.key", "Stripe", "Key");
    }
}
