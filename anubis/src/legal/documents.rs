//! The legal documents an application publishes, compiled from `config/legal.yml`.
//!
//! One YAML file names every document: its key, its title, the address it is
//! read at and the short addresses that redirect there, the one-line summary
//! the directory shows, the version in force, and whether people must accept
//! it. [`DocumentSet::from_yaml`] parses and validates it, so an application
//! that embeds the file with `include_str!` fails at boot (and its tests fail
//! in CI) on any bad edit, exactly the way `config/billing.yml` does.
//!
//! ```yaml
//! documents:
//!   - key: terms_and_conditions
//!     title: Terms and Conditions
//!     slug: terms-and-conditions
//!     aliases: [tos, terms, terms-of-service]
//!     summary: The agreement that governs your access to and use of our services.
//!     version: 2026-12-07T21:05:00Z
//!     requires_acceptance: true
//!   - key: cookie_policy
//!     title: Cookie Policy
//!     slug: cookie-policy
//!     summary: How we use cookies, and how you can control them.
//!     version: 2026-12-07T21:05:00Z
//!
//! cookies:
//!   policy: cookie_policy
//!   categories: [analytics, marketing]
//! ```
//!
//! # Versions are instants
//!
//! A document's version is the moment it was published, written as an RFC 3339
//! timestamp and held as a UTC [`DateTime`]. It is what an acceptance records
//! and what the gate compares, and it is compared as an instant, never as text:
//! a browser that writes `21:05:00.000Z` has named the same version as a file
//! that writes `21:05:00Z`.
//!
//! # Addresses
//!
//! Every document is read at `/legal/<slug>`. Its slug and each alias also
//! redirect there from the site root, and each alias does from under `/legal`,
//! which is why slugs and aliases share one namespace: two documents claiming
//! `/privacy` would leave the redirect to whichever came first. See
//! [`DocumentSet::redirects`].

use std::backtrace::{Backtrace, BacktraceStatus};
use std::collections::BTreeSet;
use std::fmt::{self, Display, Formatter};

use chrono::{DateTime, Utc};
use serde::Deserialize;

/// Where the directory of documents is read, and the parent of every document.
pub const LEGAL_PATH: &str = "/legal";

/// Root addresses that redirect to the directory.
///
/// Neither may be a document's slug or alias, since each already means the
/// directory.
const DIRECTORY_ALIASES: [&str; 2] = ["legals", "policies"];

/// The longest title a document may have.
///
/// A title is a badge in the navigation and a link in the footer, and it is a
/// single-quoted literal in the generated catalog, which is held to a 120
/// character line.
const MAX_TITLE_CHARS: usize = 80;

/// The longest summary a document may have.
///
/// The summary is the one line the directory shows under the title, and the
/// longest that fits the generated catalog's 120 character line.
const MAX_SUMMARY_CHARS: usize = 100;

/// The consent category that is always on and never configured.
///
/// Strictly necessary cookies need no consent, so a category by this name in
/// the file would be a switch that cannot be turned off.
const NECESSARY_CATEGORY: &str = "necessary";

/// One legal document, as `config/legal.yml` declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    key: String,
    title: String,
    slug: String,
    aliases: Vec<String>,
    summary: String,
    version: DateTime<Utc>,
    requires_acceptance: bool,
}

impl Document {
    /// The machine name: what an acceptance records and the API names.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The title people read, such as "Terms and Conditions".
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The last segment of the address it is read at.
    #[must_use]
    pub fn slug(&self) -> &str {
        &self.slug
    }

    /// The short and misspelled names that redirect to the document.
    #[must_use]
    pub fn aliases(&self) -> &[String] {
        &self.aliases
    }

    /// The one line the directory shows under the title.
    #[must_use]
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// The version in force: the instant it was published.
    #[must_use]
    pub fn version(&self) -> DateTime<Utc> {
        self.version
    }

    /// Whether people must accept it at sign-up, and again for each new version.
    #[must_use]
    pub fn requires_acceptance(&self) -> bool {
        self.requires_acceptance
    }

    /// The address the document is read at, such as `/legal/terms-and-conditions`.
    #[must_use]
    pub fn path(&self) -> String {
        format!("{LEGAL_PATH}/{}", self.slug)
    }
}

/// The consent categories a site asks about, and the policy that explains them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieSettings {
    policy: String,
    categories: Vec<String>,
}

impl CookieSettings {
    /// The key of the document a cookie decision records the version of.
    #[must_use]
    pub fn policy(&self) -> &str {
        &self.policy
    }

    /// The categories beyond the strictly necessary, in file order.
    #[must_use]
    pub fn categories(&self) -> &[String] {
        &self.categories
    }
}

/// The validated documents of an application, in the order the file lists them.
///
/// File order is presentation order: the badge navigation, the directory, and
/// the footer all list [`DocumentSet::documents`] as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSet {
    documents: Vec<Document>,
    cookies: Option<CookieSettings>,
}

/// The shape of `config/legal.yml` as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegalFile {
    documents: Vec<DocumentEntry>,
    #[serde(default)]
    cookies: Option<CookiesEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentEntry {
    key: String,
    title: String,
    slug: String,
    #[serde(default)]
    aliases: Vec<String>,
    summary: String,
    /// Read as text and parsed here, so a bad timestamp names its document.
    version: String,
    #[serde(default)]
    requires_acceptance: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CookiesEntry {
    policy: String,
    #[serde(default)]
    categories: Vec<String>,
}

impl DocumentSet {
    /// Parses and validates a `legal.yml` document.
    ///
    /// # Errors
    /// Returns an [`Error`] on malformed YAML, an empty document list, a
    /// malformed or repeated key, an empty title or summary, a malformed slug
    /// or alias, an address two documents claim, an address under one of the
    /// framework's reserved prefixes, a version that is not an RFC 3339
    /// timestamp, a cookie policy naming no document, or a malformed,
    /// repeated, or reserved cookie category.
    ///
    /// # Examples
    /// ```
    /// use anubis::legal::DocumentSet;
    ///
    /// let documents = DocumentSet::from_yaml("
    /// documents:
    ///   - key: terms_and_conditions
    ///     title: Terms and Conditions
    ///     slug: terms-and-conditions
    ///     aliases: [tos]
    ///     summary: The agreement that governs your use of our services.
    ///     version: 2026-12-07T21:05:00Z
    ///     requires_acceptance: true
    /// ")?;
    ///
    /// let terms = documents.find("terms_and_conditions").expect("declared above");
    /// assert_eq!(terms.path(), "/legal/terms-and-conditions");
    /// # Ok::<(), anubis::legal::documents::Error>(())
    /// ```
    pub fn from_yaml(yaml: &str) -> Result<Self, Error> {
        let file: LegalFile = serde_norway::from_str(yaml)
            .map_err(|source| Error::new(format!("legal.yml does not parse: {source}")))?;

        if file.documents.is_empty() {
            return Err(Error::new("legal.yml defines no documents".to_owned()));
        }

        let mut keys = BTreeSet::new();
        let mut addresses = BTreeSet::new();
        let mut documents = Vec::with_capacity(file.documents.len());

        for entry in file.documents {
            let document = validate_document(entry)?;

            if !keys.insert(document.key.clone()) {
                return Err(Error::new(format!(
                    "legal.yml defines document {:?} twice",
                    document.key
                )));
            }
            for address in std::iter::once(&document.slug).chain(&document.aliases) {
                if !addresses.insert(address.clone()) {
                    return Err(Error::new(format!(
                        "legal.yml claims the address {address:?} twice; a slug or alias \
                         redirects to one document only"
                    )));
                }
            }
            documents.push(document);
        }

        let cookies = file
            .cookies
            .map(|entry| validate_cookies(entry, &keys))
            .transpose()?;

        Ok(Self { documents, cookies })
    }

    /// Every document, in the order the file lists them.
    #[must_use]
    pub fn documents(&self) -> &[Document] {
        &self.documents
    }

    /// The document with this key, if the file defines one.
    #[must_use]
    pub fn find(&self, key: &str) -> Option<&Document> {
        self.documents.iter().find(|document| document.key == key)
    }

    /// The cookie consent settings, when the site asks for cookie consent.
    #[must_use]
    pub fn cookies(&self) -> Option<&CookieSettings> {
        self.cookies.as_ref()
    }

    /// The documents a person has not accepted the current version of.
    ///
    /// `accepted` is the person's `users.accepted_legal_versions`: a JSON object
    /// from document key to the newest version they accepted. A document is
    /// pending when it requires acceptance and that object holds no version at
    /// or after its current one. An entry that is not a timestamp counts as no
    /// acceptance, which keeps a corrupted projection on the safe side of the
    /// gate.
    ///
    /// # Examples
    /// ```
    /// use anubis::legal::DocumentSet;
    /// use serde_json::json;
    ///
    /// let documents = DocumentSet::from_yaml("
    /// documents:
    ///   - key: terms_and_conditions
    ///     title: Terms and Conditions
    ///     slug: terms-and-conditions
    ///     summary: The agreement.
    ///     version: 2026-12-07T21:05:00Z
    ///     requires_acceptance: true
    /// ")?;
    ///
    /// assert_eq!(documents.pending(&json!({})).len(), 1);
    /// let accepted = json!({ "terms_and_conditions": "2026-12-07T21:05:00.000Z" });
    /// assert!(documents.pending(&accepted).is_empty());
    /// # Ok::<(), anubis::legal::documents::Error>(())
    /// ```
    #[must_use]
    pub fn pending(&self, accepted: &serde_json::Value) -> Vec<&Document> {
        self.documents
            .iter()
            .filter(|document| document.requires_acceptance)
            .filter(|document| {
                let accepted_version = accepted
                    .get(&document.key)
                    .and_then(serde_json::Value::as_str)
                    .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok());
                accepted_version.is_none_or(|version| version < document.version)
            })
            .collect()
    }

    /// Every permanent redirect the site answers, as `(from, to)` paths.
    ///
    /// A slug redirects from the root to its document; an alias redirects from
    /// the root and from under `/legal`; `/legals` and `/policies` redirect to
    /// the directory. The SPA layer answers these with `308` on the server, so
    /// search engines and pasted links see the real address, and the
    /// application's router repeats them for development.
    #[must_use]
    pub fn redirects(&self) -> Vec<(String, String)> {
        let mut redirects: Vec<(String, String)> = DIRECTORY_ALIASES
            .iter()
            .map(|alias| (format!("/{alias}"), LEGAL_PATH.to_owned()))
            .collect();

        for document in &self.documents {
            let target = document.path();
            redirects.push((format!("/{}", document.slug), target.clone()));
            for alias in &document.aliases {
                redirects.push((format!("/{alias}"), target.clone()));
                redirects.push((format!("{LEGAL_PATH}/{alias}"), target.clone()));
            }
        }
        redirects
    }

    /// Renders the catalog as the frontend's generated TypeScript module.
    ///
    /// The output of `anubis legal generate-ts`, and deterministic, so CI
    /// regenerates it and fails on a plain diff. See
    /// [`crate::billing::PlanSet::to_typescript`], which is the same discipline
    /// for plans.
    #[must_use]
    pub fn to_typescript(&self) -> String {
        super::typescript::render(self)
    }
}

fn validate_document(entry: DocumentEntry) -> Result<Document, Error> {
    let DocumentEntry {
        key,
        title,
        slug,
        aliases,
        summary,
        version,
        requires_acceptance,
    } = entry;

    if !is_config_key(&key) {
        return Err(Error::new(format!(
            "legal.yml document key {key:?} must be lowercase letters, digits, and underscores"
        )));
    }
    if title.trim().is_empty() {
        return Err(Error::new(format!(
            "legal.yml document {key:?} has no title"
        )));
    }
    if summary.trim().is_empty() {
        return Err(Error::new(format!(
            "legal.yml document {key:?} has no summary"
        )));
    }
    if title.trim().chars().count() > MAX_TITLE_CHARS {
        return Err(Error::new(format!(
            "legal.yml document {key:?} has a title longer than {MAX_TITLE_CHARS} characters"
        )));
    }
    if summary.trim().chars().count() > MAX_SUMMARY_CHARS {
        return Err(Error::new(format!(
            "legal.yml document {key:?} has a summary longer than {MAX_SUMMARY_CHARS} characters; \
             it is the one line the directory shows"
        )));
    }
    for address in std::iter::once(&slug).chain(&aliases) {
        validate_address(&key, address)?;
    }

    let version = DateTime::parse_from_rfc3339(&version)
        .map_err(|source| {
            Error::new(format!(
                "legal.yml document {key:?} has version {version:?}, which is not an RFC 3339 \
                 timestamp such as 2026-12-07T21:05:00Z: {source}"
            ))
        })?
        .with_timezone(&Utc);

    Ok(Document {
        key,
        title: title.trim().to_owned(),
        slug,
        aliases,
        summary: summary.trim().to_owned(),
        version,
        requires_acceptance,
    })
}

/// Checks a slug or alias: its shape, and that it cannot shadow anything else.
fn validate_address(key: &str, address: &str) -> Result<(), Error> {
    if !is_slug(address) {
        return Err(Error::new(format!(
            "legal.yml document {key:?} has the address {address:?}; slugs and aliases are \
             lowercase letters and digits joined by single hyphens"
        )));
    }
    if address == LEGAL_PATH.trim_start_matches('/') || DIRECTORY_ALIASES.contains(&address) {
        return Err(Error::new(format!(
            "legal.yml document {key:?} claims {address:?}, which already means the directory"
        )));
    }

    // Each address also redirects from the site root, and the framework's
    // routers own these prefixes there.
    let rooted = format!("/{address}");
    if crate::spa::RESERVED_PREFIXES.contains(&rooted.as_str()) {
        return Err(Error::new(format!(
            "legal.yml document {key:?} claims {rooted:?}, which the framework's API owns"
        )));
    }
    Ok(())
}

fn validate_cookies(entry: CookiesEntry, keys: &BTreeSet<String>) -> Result<CookieSettings, Error> {
    if !keys.contains(&entry.policy) {
        return Err(Error::new(format!(
            "legal.yml names {:?} as the cookie policy, and defines no document by that key",
            entry.policy
        )));
    }

    let mut seen = BTreeSet::new();
    for category in &entry.categories {
        if !is_config_key(category) {
            return Err(Error::new(format!(
                "legal.yml cookie category {category:?} must be lowercase letters, digits, and \
                 underscores"
            )));
        }
        if category == NECESSARY_CATEGORY {
            return Err(Error::new(format!(
                "legal.yml lists the cookie category {NECESSARY_CATEGORY:?}; strictly necessary \
                 cookies are always on and are never listed"
            )));
        }
        if !seen.insert(category.as_str()) {
            return Err(Error::new(format!(
                "legal.yml lists the cookie category {category:?} twice"
            )));
        }
    }

    Ok(CookieSettings {
        policy: entry.policy,
        categories: entry.categories,
    })
}

/// Whether a word may be a document key or a cookie category.
///
/// Both cross into JSON and into generated TypeScript, where a hyphen or a
/// space would need quoting at every use. The same rule `billing.yml` applies
/// to plan keys, kept separate so neither file's rules move with the other's.
fn is_config_key(candidate: &str) -> bool {
    !candidate.is_empty()
        && !candidate.starts_with('_')
        && !candidate.ends_with('_')
        && candidate.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        })
}

/// Whether a word may be one path segment of a document's address.
fn is_slug(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.split('-').all(|word| {
            !word.is_empty()
                && word
                    .chars()
                    .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit())
        })
}

/// A `legal.yml` parsing or validation failure.
#[derive(Debug)]
pub struct Error {
    message: String,
    backtrace: Backtrace,
}

impl Error {
    fn new(message: String) -> Self {
        Self {
            message,
            backtrace: Backtrace::capture(),
        }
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

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use serde_json::json;

    use super::DocumentSet;

    const BASELINE: &str = "
documents:
  - key: terms_and_conditions
    title: Terms and Conditions
    slug: terms-and-conditions
    aliases: [tos, terms]
    summary: The agreement that governs your use of our services.
    version: 2026-12-07T21:05:00Z
    requires_acceptance: true
  - key: privacy_notice
    title: Privacy Notice
    slug: privacy-notice
    aliases: [privacy]
    summary: How we handle your personal information.
    version: 2026-11-01T09:00:00+02:00
    requires_acceptance: true
  - key: cookie_policy
    title: Cookie Policy
    slug: cookie-policy
    summary: How we use cookies.
    version: 2026-12-07T21:05:00Z

cookies:
  policy: cookie_policy
  categories: [analytics, marketing]
";

    fn with_document(entry: &str) -> String {
        format!("documents:\n{entry}")
    }

    fn rejection(yaml: &str) -> String {
        DocumentSet::from_yaml(yaml)
            .expect_err("the file must be refused")
            .to_string()
    }

    #[test]
    fn a_document_set_keeps_file_order_and_reads_every_field() {
        let documents = DocumentSet::from_yaml(BASELINE).expect("the baseline must parse");

        let keys: Vec<&str> = documents
            .documents()
            .iter()
            .map(super::Document::key)
            .collect();
        assert_eq!(
            keys,
            ["terms_and_conditions", "privacy_notice", "cookie_policy"],
            "file order is presentation order",
        );

        let terms = documents.find("terms_and_conditions").expect("declared");
        assert_eq!(terms.title(), "Terms and Conditions");
        assert_eq!(terms.slug(), "terms-and-conditions");
        assert_eq!(terms.aliases(), ["tos", "terms"]);
        assert_eq!(terms.path(), "/legal/terms-and-conditions");
        assert!(terms.requires_acceptance());

        let cookie_policy = documents.find("cookie_policy").expect("declared");
        assert!(
            !cookie_policy.requires_acceptance(),
            "acceptance is opt-in per document",
        );
        assert!(cookie_policy.aliases().is_empty(), "aliases are optional");

        let cookies = documents.cookies().expect("the file configures cookies");
        assert_eq!(cookies.policy(), "cookie_policy");
        assert_eq!(cookies.categories(), ["analytics", "marketing"]);
    }

    #[test]
    fn versions_are_held_in_utc_whatever_offset_the_file_writes() {
        let documents = DocumentSet::from_yaml(BASELINE).expect("the baseline must parse");
        let privacy = documents.find("privacy_notice").expect("declared");

        assert_eq!(
            privacy.version(),
            Utc.with_ymd_and_hms(2026, 11, 1, 7, 0, 0).unwrap(),
        );
    }

    #[test]
    fn pending_compares_versions_as_instants() {
        let documents = DocumentSet::from_yaml(BASELINE).expect("the baseline must parse");
        let keys = |accepted: serde_json::Value| -> Vec<String> {
            documents
                .pending(&accepted)
                .iter()
                .map(|document| document.key().to_owned())
                .collect()
        };

        assert_eq!(
            keys(json!({})),
            ["terms_and_conditions", "privacy_notice"],
            "a person who accepted nothing owes every required document, and only those",
        );
        assert_eq!(
            keys(json!({
                "terms_and_conditions": "2026-12-07T21:05:00.000Z",
                "privacy_notice": "2026-11-01T07:00:00Z",
            })),
            Vec::<String>::new(),
            "the same instant written differently is the same version",
        );
        assert_eq!(
            keys(json!({
                "terms_and_conditions": "2026-12-01T00:00:00Z",
                "privacy_notice": "2026-11-01T07:00:00Z",
            })),
            ["terms_and_conditions"],
            "an older acceptance leaves the newer version pending",
        );
        assert_eq!(
            keys(json!({
                "terms_and_conditions": "yesterday",
                "privacy_notice": "2026-11-01T07:00:00Z",
            })),
            ["terms_and_conditions"],
            "an unreadable entry counts as no acceptance",
        );
    }

    #[test]
    fn redirects_cover_slugs_aliases_and_the_directory() {
        let documents = DocumentSet::from_yaml(BASELINE).expect("the baseline must parse");
        let redirects = documents.redirects();
        let target_of = |from: &str| {
            redirects
                .iter()
                .find(|(source, _)| source == from)
                .map(|(_, target)| target.as_str())
        };

        assert_eq!(target_of("/tos"), Some("/legal/terms-and-conditions"));
        assert_eq!(target_of("/legal/tos"), Some("/legal/terms-and-conditions"));
        assert_eq!(
            target_of("/terms-and-conditions"),
            Some("/legal/terms-and-conditions")
        );
        assert_eq!(target_of("/privacy"), Some("/legal/privacy-notice"));
        assert_eq!(target_of("/policies"), Some("/legal"));
        assert_eq!(target_of("/legals"), Some("/legal"));
        assert_eq!(
            target_of("/legal/terms-and-conditions"),
            None,
            "the real address never redirects to itself",
        );
    }

    #[test]
    fn malformed_files_are_refused_with_a_reason() {
        assert!(rejection("documents: []").contains("defines no documents"));
        assert!(rejection("documents: [] \nextra: true").contains("does not parse"));

        let entry = |key: &str, slug: &str, aliases: &str, version: &str| {
            with_document(&format!(
                "  - key: {key}\n    title: A document\n    slug: {slug}\n    aliases: {aliases}\n    \
                 summary: What it says.\n    version: {version}\n"
            ))
        };

        assert!(
            rejection(&entry("Terms", "terms", "[]", "2026-12-07T21:05:00Z"))
                .contains("lowercase letters, digits, and underscores")
        );
        assert!(
            rejection(&entry("terms", "Terms", "[]", "2026-12-07T21:05:00Z")).contains("hyphens")
        );
        assert!(
            rejection(&entry(
                "terms",
                "terms--of-use",
                "[]",
                "2026-12-07T21:05:00Z"
            ))
            .contains("hyphens")
        );
        assert!(
            rejection(&entry("terms", "terms", "[]", "2026-12-07")).contains("RFC 3339"),
            "a date without a time is not a version",
        );
        assert!(
            rejection(&entry(
                "terms",
                "terms",
                "[policies]",
                "2026-12-07T21:05:00Z"
            ))
            .contains("already means the directory"),
        );
        assert!(
            rejection(&entry(
                "terms",
                "terms",
                "[account]",
                "2026-12-07T21:05:00Z"
            ))
            .contains("the framework's API owns"),
        );
    }

    #[test]
    fn a_summary_is_one_line() {
        let long = "word ".repeat(30);
        let entry = with_document(&format!(
            "  - key: terms\n    title: Terms\n    slug: terms\n    summary: {long}\n    \
             version: 2026-12-07T21:05:00Z\n"
        ));
        assert!(rejection(&entry).contains("the one line the directory shows"));
    }

    #[test]
    fn an_address_belongs_to_one_document() {
        let twice = with_document(
            "  - key: terms\n    title: Terms\n    slug: terms\n    summary: S.\n    version: 2026-12-07T21:05:00Z\n\
             \x20\x20- key: other\n    title: Other\n    slug: other\n    aliases: [terms]\n    summary: S.\n    \
             version: 2026-12-07T21:05:00Z\n",
        );
        assert!(rejection(&twice).contains("claims the address \"terms\" twice"));

        let same_key = with_document(
            "  - key: terms\n    title: Terms\n    slug: terms\n    summary: S.\n    version: 2026-12-07T21:05:00Z\n\
             \x20\x20- key: terms\n    title: Other\n    slug: other\n    summary: S.\n    version: 2026-12-07T21:05:00Z\n",
        );
        assert!(rejection(&same_key).contains("defines document \"terms\" twice"));
    }

    #[test]
    fn cookie_settings_are_checked_against_the_documents() {
        let document = "  - key: cookie_policy\n    title: Cookie Policy\n    slug: cookie-policy\n    \
                        summary: S.\n    version: 2026-12-07T21:05:00Z\n";

        let unknown_policy = format!("{}cookies:\n  policy: cookies\n", with_document(document));
        assert!(rejection(&unknown_policy).contains("defines no document by that key"));

        let necessary = format!(
            "{}cookies:\n  policy: cookie_policy\n  categories: [necessary]\n",
            with_document(document),
        );
        assert!(rejection(&necessary).contains("always on"));

        let repeated = format!(
            "{}cookies:\n  policy: cookie_policy\n  categories: [analytics, analytics]\n",
            with_document(document),
        );
        assert!(rejection(&repeated).contains("twice"));
    }
}
