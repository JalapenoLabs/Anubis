//! Masking secret-shaped text before a report is stored or filed.
//!
//! An error message is written by whatever failed, and what failed is often
//! holding a credential: a refused request quotes its `Authorization` header, a
//! database error quotes the connection string, a vendor quotes the key it
//! rejected. A report is stored in this deployment's database and then filed in
//! an issue tracker that more people read than run the deployment, so every
//! piece of text a [`super::Report`] holds passes through [`redact`] on the way
//! in, and nothing reaches either place unmasked.
//!
//! # One function over one registry
//!
//! [`redact`] reads one registry of patterns, configured at two levels:
//!
//! - **The framework's**, always present and never removable: every shape of
//!   secret the framework holds, mints, or is handed (the table below).
//! - **The application's**, added at boot with [`register_secret_patterns`]: a
//!   mail provider's keys, an issue tracker's tokens, a chat webhook, an LLM
//!   vendor's key prefix. An application never forks the framework to protect
//!   a secret it holds.
//!
//! ```
//! use anubis::reporting::{SecretPattern, redact, register_secret_patterns};
//!
//! register_secret_patterns([
//!     SecretPattern::prefixed("xkeysib-")?,
//!     SecretPattern::field("x-mailer-key")?,
//! ])?;
//!
//! assert_eq!(
//!     redact("the mailer refused xkeysib-0123456789abcdef"),
//!     "the mailer refused [redacted secret]",
//! );
//! assert_eq!(redact("x-mailer-key: hunter22"), "x-mailer-key: [redacted]");
//! # Ok::<(), anubis::reporting::InvalidSecretPattern>(())
//! ```
//!
//! **The registry is the process's**, because the text it protects is masked
//! by code that holds no handle to pass it through: a panic hook, a tracing
//! layer, the request span's query, a staff channel's payload. Registering
//! once at boot reaches every one of them. It only ever grows, so a later
//! registration can mask more and never less. [`Redaction`] is the same rules
//! as a value, for testing an application's patterns without touching the
//! process's.
//!
//! # What the framework masks
//!
//! | Shape | Example | Becomes |
//! |---|---|---|
//! | A PEM private key, a DKIM key among them | `-----BEGIN PRIVATE KEY-----...` | `[redacted private key]` |
//! | A credential header | `Authorization: Bearer abc` | `Authorization: [redacted]` |
//! | Credentials in a URL, `SMTP_URL`'s among them | `postgres://app:hunter2@db/x` | `postgres://app:[redacted]@db/x` |
//! | A secret-named field (below) | `password=hunter2`, `"token": "abc"` | `password=[redacted]` |
//! | A bearer or basic credential | `Bearer abc.def` | `Bearer [redacted]` |
//! | An SMTP `AUTH` exchange, its mechanism in capitals and its credential not all lowercase | `AUTH PLAIN AGFkYQBodW50ZXIy` | `AUTH PLAIN [redacted]` |
//! | A vendor key | `ghp_...`, `github_pat_...`, `sk-ant-...`, `sk-...`, `AIza...`, `xoxb-...`, `AKIA...` | `[redacted secret]` |
//! | A Stripe key or webhook secret, and the signing secret the framework mints for a webhook endpoint | `sk_live_...`, `rk_test_...`, `whsec_...` | `[redacted secret]` |
//! | A Cloudflare Turnstile key | `0x4AAAAAAA...` | `[redacted secret]` |
//! | A chat webhook address, whose path is its credential | `https://hooks.slack.com/services/T0/B0/x`, `https://discord.com/api/v10/webhooks/1/x` | `https://hooks.slack.com/[redacted]` |
//! | A JSON web token | `eyJ...eyJ...sig` | `[redacted secret]` |
//! | An email address | `ada@example.com` | `[redacted email]` |
//!
//! A secret-named field is one whose name is `password`, `secret`, `token`, an
//! API key, a session or CSRF token, an OAuth access, refresh, or id token, or
//! one of the secrets the framework keeps under a name of its own: the session
//! cookie ([`crate::auth::session::SESSION_COOKIE`]), the MFA challenge's
//! `mfa_token`, a device's `device_code` and `user_code`, a PKCE
//! `code_verifier`, an `upload_token` or `download_token`, a signed URL's
//! `X-Goog-Signature`, `X-Goog-Credential`, `X-Amz-Signature`, and
//! `X-Amz-Credential`, and the credential names `ANUBIS_SECRET_KEY`,
//! `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`, `TURNSTILE_SECRET_KEY`,
//! `REPORTING_GITHUB_TOKEN`, `DKIM_PRIVATE_KEY`, and `SMTP_URL`. The framework's
//! own opaque tokens (a session, an OAuth token, a reset link's) are random
//! base64url with no shape of their own, so they are masked by the name or the
//! header they travel under, never by their length.
//!
//! **A value under one of those names, or under a name an application added,
//! is masked when it is shaped like a secret**: eight characters or more, not
//! all of them lowercase letters. So prose that happens to follow the name
//! (`the user_code: was missing`) stays readable, and a code, a key, or a URL
//! does not. The first line of names (`password`, `token`, and the rest) masks
//! whatever follows it, as a value under a word that general has to be.
//!
//! **Email addresses are always masked.** Nothing about a fault is easier to
//! fix for knowing whose address was involved, and an issue tracker is not
//! somewhere a privacy policy has promised to keep one.
//!
//! # After decoding
//!
//! A secret quoted inside a URL or a JSON string is often escaped: `%2B` in a
//! token, `\u002d` in JSON, `\/` for every slash of a webhook's address, `\"`
//! around every key of JSON quoted inside JSON. So the text is masked as
//! written, and then once more as a decoded copy, every escape in it
//! (`%XX`, `\uXXXX`, `\xXX`, `\/`, `\"`) decoded, escapes nested inside
//! escapes included. **The decoded reading may add masks and never removes
//! one**, and it adds one only where an escape hid it:
//!
//! - A mask the decoded copy finds is laid over the bytes of the text as
//!   written it was decoded from (`Bearer abcdefgh%2Bijklmnop` reads
//!   `Bearer [redacted]`), when an escape lies inside its match or right
//!   against it. Against it is where an escape decides whether a word starts
//!   or ends: `key%3Dsk-ant-...` as written has no word boundary before the
//!   key, and decoded it does. A match with no escape in or against it reads
//!   the same as written, and the reading as written already decided it.
//! - Beside a mask the text as written already has, the escape has to lie in
//!   what the new mask adds. Decoded, `postgres://app:hunt%2Fer2@db.internal`
//!   holds a slash the URL rule stops at, and the address rule would read
//!   `er2@db.internal`; the password stays masked as written and the host
//!   stays readable.
//! - Every mask the text as written has stays, so a `%22` inside a password
//!   never cuts it short.
//!
//! **Nothing decoded is ever written out**: the masks are written over the
//! text as written, and every escape outside them stays as it was. So text
//! that holds no secret is never changed by redaction, a fault quoting it
//! keeps its fingerprint, and a control character an escape spells (`%00`)
//! never reaches a report or a `JSONB` column.
//!
//! # What it cannot do
//!
//! It recognizes shapes, so a secret with no recognizable shape (a password
//! printed bare in the middle of a sentence) passes through. The first line of
//! defence is still the one the framework already asks for: never put a secret
//! into an error message. This is the second.

mod decode;

use std::fmt::{self, Display, Formatter};
use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, RwLock};

use regex::{Regex, RegexSet};
use url::form_urlencoded;

use self::decode::Decoded;
use crate::auth::session::SESSION_COOKIE;

/// What a secret recognized by its shape reads as once masked.
const MASKED_SECRET: &str = "[redacted secret]";

/// What a value masked beside its name (a header's, a field's, a URL's user)
/// reads as.
const MASKED: &str = "[redacted]";

/// The fewest characters a prefixed secret carries after its prefix.
///
/// A key is tens of characters past its prefix. Eight keeps a sentence that
/// names the prefix (`keys start with xkeysib-`) readable, which matters
/// because a masked word in a fault's message moves its fingerprint.
const PREFIXED_MIN_BODY: usize = 8;

/// The fewest characters a registered prefix holds.
///
/// A shorter one (`x`, `sk`) is the first letters of ordinary words, and a
/// prefix that masks words masks the faults that mention them.
const PREFIX_MIN_CHARS: usize = 4;

/// The fewest characters an application's field name holds.
///
/// A shorter name (`a`, `id`, `key`) is a word ordinary text puts a colon
/// after.
const FIELD_NAME_MIN_CHARS: usize = 4;

/// The longest field name an application registers.
const FIELD_NAME_MAX_CHARS: usize = 100;

/// The most of a request's query [`Redaction::redact_query`] reads, in bytes.
///
/// Two kibibytes is dozens of ordinary parameters, more than any report needs
/// to say which request it was, and small enough that masking it costs
/// microseconds however large the query that arrived.
pub(crate) const QUERY_LIMIT: usize = 2_048;

/// The fewest characters a value under a named secret holds to be masked as
/// one; see [`is_secret_shaped`].
const SECRET_VALUE_MIN_CHARS: usize = 8;

/// The general names a field holding a secret goes by, as one alternation.
///
/// Whatever follows one of these in text is masked, because a value under a
/// word this general can be any shape. Shared by the text rule and by
/// [`Redaction::is_secret_name`], which a structured payload's keys are
/// checked against.
const SECRET_NAMES: &str = "password|passwd|pwd|secret|client_secret|token|access_token|\
    refresh_token|id_token|api_?key|session|session_?id|csrf";

/// The names the framework's own secrets travel under, as one alternation.
///
/// A value after one of these in text is masked when it is shaped like a
/// secret ([`is_secret_shaped`]), so prose that happens to follow the name
/// stays readable. The session cookie's name is added from [`SESSION_COOKIE`]
/// so the two never drift.
const NAMED_SECRETS: &str = "mfa_token|device_code|user_code|code_verifier|upload_token|\
    download_token|x-goog-signature|x-goog-credential|x-amz-signature|x-amz-credential|\
    anubis_secret_key|stripe_secret_key|stripe_webhook_secret|turnstile_secret_key|\
    reporting_github_token|dkim_private_key|smtp_url";

/// What separates a name from its value in text: `name=`, `name: `,
/// `"name": "`, and the like.
const NAME_SEPARATOR: &str = r#"["']?\s*[:=]\s*["']?"#;

/// A value after a name, up to whatever ends one in a query, JSON, or prose.
const NAMED_VALUE: &str = r#"[^\s"'&,;}]+"#;

/// One rule as written: what it finds, which part of a match it masks, what
/// that part reads as once masked, and whether a found value is masked.
#[derive(Debug, Clone, Copy)]
struct RuleSpec {
    pattern: &'static str,
    /// The capture group masked: `0` for the whole match, or the group
    /// holding the value when the rest of the match (a header's name, a
    /// URL's user) stays readable.
    group: usize,
    text: &'static str,
    /// Whether the masked part is masked: always, or only when it looks like
    /// what the rule is for.
    accepts: fn(&str) -> bool,
}

/// A value any rule but a shape-checked one masks, whatever it is.
fn any_value(_value: &str) -> bool {
    true
}

/// The framework's rules up to the secret-named field, in the order applied.
///
/// The order matters in two places. A private key goes first because its body
/// would otherwise be shredded into fragments by the token rules and partly
/// survive. Credentials in a URL go before email addresses, because
/// `app:hunter2@db.internal` is shaped like an address and masking it as one
/// would hide the host somebody needs to see.
const RULES_BEFORE_FIELDS: &[RuleSpec] = &[
    RuleSpec {
        pattern: r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
        group: 0,
        text: "[redacted private key]",
        accepts: any_value,
    },
    RuleSpec {
        pattern: r"(?i)\b(?:authorization|proxy-authorization|cookie|set-cookie|x-api-key|api-key)\s*[:=]\s*([^\r\n]+)",
        group: 1,
        text: MASKED,
        accepts: any_value,
    },
    // The user may be empty, as a Redis URL's password-only form is.
    RuleSpec {
        pattern: r"(?i)\b[a-z][a-z0-9+.\-]*://[^\s:/@]*:([^\s@/]+)@",
        group: 1,
        text: MASKED,
        accepts: any_value,
    },
];

/// The framework's rules after the secret-named field, in the order applied.
///
/// An application's shapes run after these and before [`RULES_LAST`].
const RULES_AFTER_FIELDS: &[RuleSpec] = &[
    RuleSpec {
        pattern: r"(?i)\b(?:bearer|basic)\s+([A-Za-z0-9._~+/=\-]{8,})",
        group: 1,
        text: MASKED,
        accepts: any_value,
    },
    // The mechanism as the protocol writes it, in capitals, and a credential
    // that reads as encoded, so "does not support AUTH LOGIN authentication"
    // and "AUTH PLAIN Credentials rejected" are sentences.
    RuleSpec {
        pattern: r"\bAUTH\s+(?:PLAIN|LOGIN|XOAUTH2|CRAM-MD5)\s+([A-Za-z0-9+/]{8,}={0,2})",
        group: 1,
        text: MASKED,
        accepts: is_encoded,
    },
    RuleSpec {
        pattern: r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-ant-[A-Za-z0-9_\-]{10,}|sk-[A-Za-z0-9_\-]{20,}|AIza[0-9A-Za-z_\-]{30,}|xox[abprs]-[A-Za-z0-9\-]{10,}|AKIA[0-9A-Z]{16})",
        group: 0,
        text: MASKED_SECRET,
        accepts: any_value,
    },
    RuleSpec {
        pattern: r"\b(?:(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{10,}|whsec_[A-Za-z0-9_\-+/=]{10,}|0x4AAAAAAA[A-Za-z0-9_\-]{8,})",
        group: 0,
        text: MASKED_SECRET,
        accepts: any_value,
    },
    RuleSpec {
        pattern: r"(?i)\bhttps?://(?:(?:canary|ptb)\.)?discord(?:app)?\.com/api/(?:v[0-9]+/)?webhooks/[0-9]+/([A-Za-z0-9_\-]+)",
        group: 1,
        text: MASKED,
        accepts: any_value,
    },
    // A kind and at least two segments after it, so the bare address in a
    // sentence about webhooks is left alone.
    RuleSpec {
        pattern: r"(?i)\bhttps?://hooks\.slack\.com/([a-z]+/[A-Za-z0-9_\-]+/[A-Za-z0-9/_\-]+)",
        group: 1,
        text: MASKED,
        accepts: any_value,
    },
];

/// The framework's last rules, after an application's shapes.
///
/// An email address goes last, so a shape holding an `@` is masked as what
/// it is rather than as an address.
const RULES_LAST: &[RuleSpec] = &[
    RuleSpec {
        pattern: r"\beyJ[A-Za-z0-9_\-]{5,}\.[A-Za-z0-9_\-]{5,}\.[A-Za-z0-9_\-]{5,}",
        group: 0,
        text: MASKED_SECRET,
        accepts: any_value,
    },
    RuleSpec {
        pattern: r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}",
        group: 0,
        text: "[redacted email]",
        accepts: any_value,
    },
];

/// Held while an application's patterns are compiled into the process's
/// rules, so two registrations at once cannot each build on the rules before
/// the other and lose one.
static REGISTERING: Mutex<()> = Mutex::new(());

/// The framework's rules alone, compiled once per process.
static FRAMEWORK: LazyLock<Redaction> =
    LazyLock::new(|| Redaction::build(&[], &[]).expect("the framework's redaction rules compile"));

/// The process's rules: the framework's and whatever the application added.
///
/// Swapped whole when [`register_secret_patterns`] adds to it, which compiles
/// the new rules before it takes the lock, so a reader holds the version it
/// started with and never waits on a compile.
static ACTIVE: LazyLock<RwLock<Arc<Redaction>>> =
    LazyLock::new(|| RwLock::new(Arc::new(FRAMEWORK.clone())));

/// Masks every secret-shaped span of `text`, with the process's patterns.
///
/// The framework's patterns and every one an application registered with
/// [`register_secret_patterns`]; see the module docs for which.
///
/// # Examples
/// ```
/// use anubis::reporting::redact;
///
/// let masked = redact("GET /x failed: Authorization: Bearer sk-ant-oat01-abc");
/// assert_eq!(masked, "GET /x failed: Authorization: [redacted]");
/// ```
#[must_use]
pub fn redact(text: &str) -> String {
    active().redact(text)
}

/// Adds an application's secret patterns to every redaction in the process.
///
/// Call it at boot, before anything is logged, beside creating the
/// [`super::Reporter`]: every report, the request span's query, and every staff
/// channel message masks them from then on. Calling it again adds to what
/// is already registered; nothing is ever taken away.
///
/// A pattern that masks ordinary words moves the fingerprint of every fault
/// that quotes them, so each is filed once more; [`SecretPattern`]'s
/// constructors refuse the shapes that would.
///
/// # Errors
/// Returns [`InvalidSecretPattern::Combined`] when the patterns registered so
/// far and `patterns` do not compile together, which a few very broad
/// patterns can do, and leaves the process's rules as they were.
pub fn register_secret_patterns(
    patterns: impl IntoIterator<Item = SecretPattern>,
) -> Result<(), InvalidSecretPattern> {
    let _registering = REGISTERING.lock().unwrap_or_else(PoisonError::into_inner);
    let extended = active().as_ref().clone().with(patterns)?;
    *ACTIVE.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(extended);
    Ok(())
}

/// Whether `name` is one a field holding a secret goes by, such as `password`
/// or `api_key`, by the process's patterns.
///
/// For structured data, where a value sits under its name rather than beside
/// it in text: a value under such a name is a secret whatever it looks like.
pub(crate) fn is_secret_name(name: &str) -> bool {
    active().is_secret_name(name)
}

/// A URL's query, decoded and masked, as the request span logs it and a
/// report quotes it, by the process's patterns. See [`Redaction::redact_query`].
pub(crate) fn redact_query(query: &str) -> String {
    active().redact_query(query)
}

/// The process's rules as they stand.
fn active() -> Arc<Redaction> {
    Arc::clone(&ACTIVE.read().unwrap_or_else(PoisonError::into_inner))
}

/// A shape of secret an application holds, for [`register_secret_patterns`].
///
/// Three kinds, each checked when it is made so a bad one fails at boot
/// rather than masking nothing, or everything:
///
/// | Constructor | Recognizes | Becomes |
/// |---|---|---|
/// | [`SecretPattern::prefixed`] | A token starting with a fixed prefix: `xkeysib-...`, `ATATT...`, a webhook's `https://hooks.example.com/...` | `[redacted secret]` |
/// | [`SecretPattern::field`] | A value shaped like a secret under a name, in a header, a query, JSON, or a structured payload: `x-mailer-key: ...` | `x-mailer-key: [redacted]` |
/// | [`SecretPattern::regex`] | Any other shape, written as a pattern | `[redacted secret]` |
#[derive(Debug, Clone)]
pub struct SecretPattern {
    kind: PatternKind,
}

#[derive(Debug, Clone)]
enum PatternKind {
    /// A pattern masked whole.
    Shape(String),
    /// A field name whose value is masked, escaped for a pattern.
    Field(String),
}

impl SecretPattern {
    /// A secret recognized by the fixed text it starts with.
    ///
    /// Matches `prefix` followed by at least eight token characters (letters,
    /// digits, and `_ - . ~ + / =`), and masks the whole of it. A prefix that
    /// starts with a letter or digit must also start a word, so `ATATT` never
    /// matches inside `CATATTACK...`. A URL's prefix (`https://hooks.example.com/`)
    /// masks everything after it, path included.
    ///
    /// # Errors
    /// Returns [`InvalidSecretPattern::Prefix`] for a prefix of fewer than four
    /// characters, one holding whitespace, or one with no letter or digit in
    /// it (`----`), any of which would mask ordinary text.
    pub fn prefixed(prefix: &str) -> Result<Self, InvalidSecretPattern> {
        if prefix.chars().count() < PREFIX_MIN_CHARS
            || prefix.contains(char::is_whitespace)
            || !prefix.contains(char::is_alphanumeric)
        {
            return Err(InvalidSecretPattern::Prefix);
        }

        let boundary = if prefix.starts_with(|first: char| first.is_alphanumeric()) {
            r"\b"
        } else {
            ""
        };
        // The body may hold a full stop but never end on one, so a sentence
        // ending in a key keeps its full stop.
        let body_head = PREFIXED_MIN_BODY - 1;
        Ok(Self {
            kind: PatternKind::Shape(format!(
                r"{boundary}{}[A-Za-z0-9_~+/=.\-]{{{body_head},}}[A-Za-z0-9_~+/=\-]",
                regex::escape(prefix),
            )),
        })
    }

    /// A secret recognized by the name it travels under.
    ///
    /// Masks the value after `name` in text (`name: value`, `name=value`,
    /// `"name": "value"`, case ignored) when it is shaped like a secret (eight
    /// characters or more, not all lowercase letters), a query parameter of
    /// that name, and a structured payload's value under that key.
    ///
    /// # Errors
    /// Returns [`InvalidSecretPattern::FieldName`] for a name shorter than four
    /// characters (`id`, `key`, words ordinary text puts a colon after), longer
    /// than a hundred, holding anything but letters, digits, `_`, `-`, and `.`,
    /// or starting or ending with anything but a letter or a digit, where no
    /// word boundary would fall and the name would mask nothing.
    pub fn field(name: &str) -> Result<Self, InvalidSecretPattern> {
        let bounded = name.starts_with(|first: char| first.is_ascii_alphanumeric())
            && name.ends_with(|last: char| last.is_ascii_alphanumeric());
        let length = name.chars().count();
        let well_formed = bounded
            && (FIELD_NAME_MIN_CHARS..=FIELD_NAME_MAX_CHARS).contains(&length)
            && name
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "_-.".contains(character));
        if !well_formed {
            return Err(InvalidSecretPattern::FieldName);
        }

        Ok(Self {
            kind: PatternKind::Field(regex::escape(name)),
        })
    }

    /// A secret recognized by `pattern`, in the `regex` crate's syntax.
    ///
    /// Every match is masked whole. Prefer [`SecretPattern::prefixed`] where a
    /// prefix says it: a pattern is easy to write too wide, and one that matches
    /// ordinary words masks every fault that quotes them.
    ///
    /// # Errors
    /// Returns [`InvalidSecretPattern::Regex`] when `pattern` does not compile,
    /// and [`InvalidSecretPattern::MatchesEmpty`] when it can match an empty
    /// span anywhere (`a*`, `\b`, `x*\b`), which would mask between
    /// characters of every report.
    pub fn regex(pattern: &str) -> Result<Self, InvalidSecretPattern> {
        Regex::new(pattern).map_err(|error| InvalidSecretPattern::Regex(error.to_string()))?;
        // Asked of the pattern's syntax rather than of a sample text, because
        // an empty match at a word boundary is invisible in a text that has
        // none.
        let syntax = regex_syntax::parse(pattern)
            .map_err(|error| InvalidSecretPattern::Regex(error.to_string()))?;
        if syntax.properties().minimum_len() == Some(0) {
            return Err(InvalidSecretPattern::MatchesEmpty);
        }

        Ok(Self {
            kind: PatternKind::Shape(pattern.to_owned()),
        })
    }
}

/// Why a [`SecretPattern`] was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum InvalidSecretPattern {
    /// A prefix of fewer than four characters, one holding whitespace, or one
    /// with no letter or digit.
    Prefix,
    /// A field name shorter than four characters or longer than a hundred,
    /// holding a character a name does not, or not starting and ending with a
    /// letter or a digit.
    FieldName,
    /// A pattern that does not compile, with the `regex` crate's reason.
    Regex(String),
    /// A pattern that can match an empty span.
    MatchesEmpty,
    /// Patterns that each compile but not all together, with the `regex`
    /// crate's reason: usually a size limit a few very broad patterns reach.
    Combined(String),
}

impl Display for InvalidSecretPattern {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Prefix => write!(
                f,
                "a secret's prefix needs at least {PREFIX_MIN_CHARS} characters, a letter or a \
                 digit, and no whitespace"
            ),
            Self::FieldName => write!(
                f,
                "a secret's field name is {FIELD_NAME_MIN_CHARS} to {FIELD_NAME_MAX_CHARS} \
                 letters, digits, `_`, `-`, or `.`, starting and ending with a letter or a digit"
            ),
            Self::Regex(reason) => write!(f, "a secret's pattern does not compile: {reason}"),
            Self::MatchesEmpty => f.write_str(
                "a secret's pattern can match an empty span, so it would mask between characters",
            ),
            Self::Combined(reason) => {
                write!(f, "the secret patterns do not compile together: {reason}")
            }
        }
    }
}

impl std::error::Error for InvalidSecretPattern {}

/// A rule before it is compiled: its pattern, the group it masks, what that
/// reads as, and which values it masks.
type Uncompiled = (String, usize, &'static str, fn(&str) -> bool);

/// One rule, compiled.
#[derive(Debug, Clone)]
struct Rule {
    pattern: Regex,
    group: usize,
    text: &'static str,
    accepts: fn(&str) -> bool,
}

/// A span of a text one rule masks.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mask {
    /// The bytes masked.
    span: Range<usize>,
    /// What they read as.
    text: &'static str,
    /// The rule's whole match, the name or the prefix it kept included.
    matched: Range<usize>,
}

/// A set of redaction rules: the framework's, and any an application added.
///
/// The value [`redact`] runs, for testing an application's patterns without
/// registering them in the process:
///
/// ```
/// use anubis::reporting::{Redaction, SecretPattern};
///
/// let redaction = Redaction::framework().with([SecretPattern::prefixed("ATATT")?])?;
///
/// assert_eq!(
///     redaction.redact("the tracker refused ATATT3xFfGF0abcdefghij"),
///     "the tracker refused [redacted secret]",
/// );
/// # Ok::<(), anubis::reporting::InvalidSecretPattern>(())
/// ```
#[derive(Debug, Clone)]
pub struct Redaction {
    /// Every rule, in the order applied.
    rules: Vec<Rule>,
    /// Every rule's pattern at once, so text with nothing to mask, the usual
    /// case, costs one pass rather than one per rule.
    any: RegexSet,
    /// A whole field name that is a secret's, case ignored.
    secret_name: Regex,
    /// What an application added, kept so adding more rebuilds from both
    /// levels.
    shapes: Vec<String>,
    fields: Vec<String>,
}

impl Redaction {
    /// The framework's patterns alone.
    #[must_use]
    pub fn framework() -> Self {
        FRAMEWORK.clone()
    }

    /// These rules and `patterns` besides.
    ///
    /// # Errors
    /// Returns [`InvalidSecretPattern::Combined`] when the rules and
    /// `patterns` do not compile together.
    pub fn with(
        self,
        patterns: impl IntoIterator<Item = SecretPattern>,
    ) -> Result<Self, InvalidSecretPattern> {
        let mut shapes = self.shapes;
        let mut fields = self.fields;
        for pattern in patterns {
            match pattern.kind {
                PatternKind::Shape(shape) => shapes.push(shape),
                PatternKind::Field(field) => fields.push(field),
            }
        }

        Self::build(&shapes, &fields)
    }

    /// Compiles the framework's rules with an application's `shapes` and
    /// `fields` in their places.
    ///
    /// Each application pattern compiled on its own when it was made, so what
    /// can fail here is their compiling together, past a size limit.
    fn build(shapes: &[String], fields: &[String]) -> Result<Self, InvalidSecretPattern> {
        let named = std::iter::once(NAMED_SECRETS.to_owned())
            .chain(std::iter::once(regex::escape(SESSION_COOKIE)))
            .chain(fields.iter().cloned())
            .collect::<Vec<_>>()
            .join("|");
        let field_rules = [
            (
                format!(r"(?i)\b(?:{SECRET_NAMES})\b{NAME_SEPARATOR}({NAMED_VALUE})"),
                any_value as fn(&str) -> bool,
            ),
            (
                format!(r"(?i)\b(?:{named})\b{NAME_SEPARATOR}({NAMED_VALUE})"),
                is_secret_shaped,
            ),
        ];

        let ordered: Vec<Uncompiled> = RULES_BEFORE_FIELDS
            .iter()
            .map(|spec| (spec.pattern.to_owned(), spec.group, spec.text, spec.accepts))
            .chain(
                field_rules
                    .into_iter()
                    .map(|(pattern, accepts)| (pattern, 1, MASKED, accepts)),
            )
            .chain(
                RULES_AFTER_FIELDS
                    .iter()
                    .map(|spec| (spec.pattern.to_owned(), spec.group, spec.text, spec.accepts)),
            )
            .chain(shapes.iter().map(|shape| {
                (
                    shape.clone(),
                    0,
                    MASKED_SECRET,
                    any_value as fn(&str) -> bool,
                )
            }))
            .chain(
                RULES_LAST
                    .iter()
                    .map(|spec| (spec.pattern.to_owned(), spec.group, spec.text, spec.accepts)),
            )
            .collect();

        let combined = |error: regex::Error| InvalidSecretPattern::Combined(error.to_string());
        let rules = ordered
            .iter()
            .map(|&(ref pattern, group, text, accepts)| {
                Ok(Rule {
                    pattern: Regex::new(pattern).map_err(combined)?,
                    group,
                    text,
                    accepts,
                })
            })
            .collect::<Result<_, InvalidSecretPattern>>()?;
        let any = RegexSet::new(ordered.iter().map(|(pattern, ..)| pattern)).map_err(combined)?;
        let secret_name =
            Regex::new(&format!("(?i)^(?:{SECRET_NAMES}|{named})$")).map_err(combined)?;

        Ok(Self {
            rules,
            any,
            secret_name,
            shapes: shapes.to_vec(),
            fields: fields.to_vec(),
        })
    }

    /// Masks every secret-shaped span of `text`, as written or once decoded;
    /// see the module docs for which.
    #[must_use]
    pub fn redact(&self, text: &str) -> String {
        let as_written = self.masks(text);
        if !text.contains(['%', '\\']) {
            return View::of(text, &as_written).text;
        }

        let decoded = Decoded::of(text);
        let mut hidden_by_escapes = Vec::new();
        for found in self.masks(&decoded.text) {
            let span = decoded.origin(found.span.clone());
            if covered(&as_written, &span) {
                continue;
            }
            // Only what an escape hid. Beside a mask the text as written
            // already has, the escape has to be in what this one adds:
            // `app:hunt%2Fer2@db.internal`, decoded, reads an address from the
            // password's tail to the host, which no escape hid. Anywhere else,
            // the escape is in the match or right against it, where it decides
            // whether a word starts there: `key%3Dsk-ant-...` as written has no
            // word boundary before the key, and decoded it does.
            let hidden = if overlaps_any(&as_written, &span) {
                decoded
                    .bytes(found.span)
                    .any(|(origin, escaped)| escaped && !covered(&as_written, &origin))
            } else {
                let edges = found.matched.start.saturating_sub(1)
                    ..(found.matched.end + 1).min(decoded.text.len());
                decoded.escaped(edges)
            };
            if hidden {
                hidden_by_escapes.push(Mask {
                    span,
                    text: found.text,
                    matched: decoded.origin(found.matched),
                });
            }
        }

        // The masks written over the text as written: nothing decoded is ever
        // written out.
        View::of(text, &merged(as_written, hidden_by_escapes)).text
    }

    /// The spans of `text` every rule masks, in order, as written.
    ///
    /// Each rule reads the text as the rules before it left it, their masks in
    /// place, exactly as replacing one rule's matches after another would; the
    /// spans are kept in `text`'s own offsets, so a reading of a decoded text
    /// can be laid back over the text it was decoded from.
    fn masks(&self, text: &str) -> Vec<Mask> {
        let mut masks = Vec::new();
        if !self.any.is_match(text) {
            return masks;
        }

        for rule in &self.rules {
            let view = View::of(text, &masks);
            let found: Vec<Mask> = rule
                .pattern
                .captures_iter(&view.text)
                .filter_map(|captures| {
                    let masked = captures.get(rule.group)?;
                    if !(rule.accepts)(masked.as_str()) {
                        return None;
                    }
                    let whole = captures.get(0)?;
                    Some(Mask {
                        span: view.origin(masked.range()),
                        text: rule.text,
                        matched: view.origin(whole.range()),
                    })
                })
                .collect();
            masks = merged(masks, found);
        }
        masks
    }

    /// Whether `name`, whole and case ignored, is one a field holding a
    /// secret goes by.
    pub(crate) fn is_secret_name(&self, name: &str) -> bool {
        self.secret_name.is_match(name.trim())
    }

    /// A URL's query, decoded and masked, as the request span logs it and a
    /// report quotes it.
    ///
    /// **Decoded before it is masked**, because a query spells an address's
    /// `@` as `%40` and the email rule would let it pass. Then read as the
    /// pairs it is, and a credential's value is masked whole (see
    /// [`Redaction::is_credential_parameter`]): decoding turns `+` into a space
    /// and the text rule stops at whitespace, so a password with a space in it
    /// would keep its second word. What is left goes through
    /// [`Redaction::redact`] for every shape it knows.
    ///
    /// **Only the first [`QUERY_LIMIT`] bytes are read**, cut after the last
    /// whole pair inside them and marked `[cut]`. A request line can carry
    /// hundreds of kilobytes of query, every request's span records one, and
    /// a stranger needs no account to send it, so what this costs is bounded
    /// whatever arrives; a report needs a query's first few pairs, not all of
    /// them.
    pub(crate) fn redact_query(&self, query: &str) -> String {
        let cut = query.len() > QUERY_LIMIT;
        let query = if cut {
            // After the last whole pair, so no value is split part way and
            // half a secret is never read as something else.
            let head = &query[..query.floor_char_boundary(QUERY_LIMIT)];
            &head[..head.rfind('&').unwrap_or(0)]
        } else {
            query
        };

        let pairs: Vec<String> = form_urlencoded::parse(query.as_bytes())
            .map(|(name, value)| {
                if self.is_credential_parameter(&name) {
                    return format!("{name}=[redacted]");
                }
                format!("{name}={value}")
            })
            .collect();
        let mut masked = self.redact(&pairs.join("&"));
        if cut {
            if !masked.is_empty() {
                masked.push('&');
            }
            masked.push_str("[cut]");
        }
        masked
    }

    /// Whether a query parameter named `name` carries a credential.
    ///
    /// A secret's name, whole or as any part of a name split on `_`, `-` and
    /// `.`, because the text rule's word boundary never falls after an
    /// underscore and so lets `reset_token=` pass. And any `code`, such as an
    /// OAuth callback's, which the text rules leave alone unless it is one of
    /// the framework's named codes (`device_code`, `user_code`): a fault's
    /// message naming a bare code is a fingerprint, and masking it there would
    /// move every one. A query is never hashed, so it can afford to be
    /// stricter, at the cost of a `country_code` read as `[redacted]`. An OAuth
    /// `state` is kept: it is a nonce, spent by the time anything fails.
    fn is_credential_parameter(&self, name: &str) -> bool {
        self.is_secret_name(name)
            || name
                .split(['_', '-', '.'])
                .any(|part| part.eq_ignore_ascii_case("code") || self.is_secret_name(part))
    }
}

/// Whether a value after a named secret is shaped like one: eight characters
/// or more, not all of them lowercase letters.
///
/// A code, a key, a signature, or a URL is; a word of prose is not, so `the
/// user_code: was missing` stays readable.
fn is_secret_shaped(value: &str) -> bool {
    value.chars().count() >= SECRET_VALUE_MIN_CHARS
        && value
            .chars()
            .any(|character| !character.is_ascii_lowercase())
}

/// Whether an SMTP `AUTH` exchange's credential reads as base64 rather than a
/// word: a digit, a `+`, `/` or `=`, or a capital after a small letter.
///
/// `AUTH PLAIN AGFkYQ...` is a credential; `AUTH PLAIN Credentials rejected` is
/// a sentence.
fn is_encoded(value: &str) -> bool {
    value
        .chars()
        .any(|character| character.is_ascii_digit() || "+/=".contains(character))
        || value
            .as_bytes()
            .windows(2)
            .any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())
}

/// A text as the next rule reads it: the masks so far in place, and where
/// each of its bytes stands in the text underneath.
struct View {
    text: String,
    /// The view's stretches in order: its own range, the text's range under
    /// it, and whether it is a mask.
    stretches: Vec<(Range<usize>, Range<usize>, bool)>,
}

impl View {
    /// `text` with `masks` (in order, never overlapping) written in.
    fn of(text: &str, masks: &[Mask]) -> Self {
        let mut view = String::with_capacity(text.len());
        let mut stretches = Vec::with_capacity(masks.len() * 2 + 1);
        let mut written = 0;
        for mask in masks {
            if written < mask.span.start {
                let start = view.len();
                view.push_str(&text[written..mask.span.start]);
                stretches.push((start..view.len(), written..mask.span.start, false));
            }
            let start = view.len();
            view.push_str(mask.text);
            stretches.push((start..view.len(), mask.span.clone(), true));
            written = mask.span.end;
        }
        if written < text.len() {
            let start = view.len();
            view.push_str(&text[written..]);
            stretches.push((start..view.len(), written..text.len(), false));
        }

        Self {
            text: view,
            stretches,
        }
    }

    /// The span of the text underneath that `range` of the view covers, widened
    /// to the whole of any mask it reaches into.
    ///
    /// The stretches are in order, so each end is found by a binary search,
    /// and a text with many masks costs no more per match than one with few.
    fn origin(&self, range: Range<usize>) -> Range<usize> {
        let starting = self
            .stretches
            .partition_point(|(view, ..)| view.end <= range.start);
        let start = self
            .stretches
            .get(starting)
            .map_or(range.start, |(view, text, masked)| {
                if *masked {
                    return text.start;
                }
                text.start + (range.start - view.start)
            });
        let ending = self
            .stretches
            .partition_point(|(view, ..)| view.end < range.end);
        let end = self
            .stretches
            .get(ending)
            .filter(|(view, ..)| view.start < range.end)
            .map_or(range.end, |(view, text, masked)| {
                if *masked {
                    return text.end;
                }
                text.start + (range.end - view.start)
            });
        start..end
    }
}

/// `masks` and `more`, each in the order its spans start, as one list in
/// order with every group that overlaps merged into one mask, which reads as
/// the widest of them; at equal width, as the one of `more`, the mask laid
/// over the others.
///
/// One pass over both, so laying a rule's every match over the masks so far
/// costs the length of the two lists, never their product.
fn merged(masks: Vec<Mask>, more: Vec<Mask>) -> Vec<Mask> {
    let mut held = masks.into_iter().peekable();
    let mut laid = more.into_iter().peekable();
    let mut result: Vec<Mask> = Vec::with_capacity(held.len() + laid.len());
    let mut widest = 0;
    loop {
        let held_first = |first: &Mask| {
            laid.peek()
                .is_none_or(|second| first.span.start <= second.span.start)
        };
        let (mask, laid_over) = if let Some(mask) = held.next_if(held_first) {
            (mask, false)
        } else if let Some(mask) = laid.next() {
            (mask, true)
        } else {
            break;
        };

        if let Some(last) = result.last_mut()
            && mask.span.start < last.span.end
        {
            if mask.span.len() > widest || (laid_over && mask.span.len() == widest) {
                widest = mask.span.len();
                last.text = mask.text;
            }
            last.span.end = last.span.end.max(mask.span.end);
            last.matched =
                last.matched.start.min(mask.matched.start)..last.matched.end.max(mask.matched.end);
            continue;
        }
        widest = mask.span.len();
        result.push(mask);
    }
    result
}

/// Whether any of `masks` (in order, never overlapping) shares a byte with
/// `span`, found by a binary search for the first that ends after its start.
fn overlaps_any(masks: &[Mask], span: &Range<usize>) -> bool {
    masks
        .get(masks.partition_point(|mask| mask.span.end <= span.start))
        .is_some_and(|mask| mask.span.start < span.end)
}

/// Whether every byte of `span` is already under one of `masks` (in order,
/// never overlapping), walked from the first that ends after its start.
fn covered(masks: &[Mask], span: &Range<usize>) -> bool {
    let mut reached = span.start;
    let first = masks.partition_point(|mask| mask.span.end <= span.start);
    for mask in &masks[first..] {
        if reached >= span.end || mask.span.start > reached {
            break;
        }
        reached = mask.span.end;
    }
    reached >= span.end
}

#[cfg(test)]
mod tests {
    use super::{InvalidSecretPattern, Redaction, SecretPattern, redact, redact_query};

    /// The framework's rules and one application's, as a value, so these
    /// tests never register anything in the process the other tests share.
    fn with_application_patterns() -> Redaction {
        Redaction::framework()
            .with([
                SecretPattern::prefixed("xkeysib-").expect("a valid prefix"),
                SecretPattern::prefixed("ATATT").expect("a valid prefix"),
                SecretPattern::prefixed("https://hooks.example.com/services/")
                    .expect("a valid prefix"),
                SecretPattern::field("x-mailer-key").expect("a valid name"),
                SecretPattern::regex(r"\bllm-[0-9a-f]{32}\b").expect("a valid pattern"),
            ])
            .expect("the patterns compile together")
    }

    #[test]
    fn a_query_is_decoded_before_it_is_masked() {
        assert_eq!(
            redact_query("email=a%40b.com&token=x&password=my+secret+phrase&page=2"),
            "email=[redacted email]&token=[redacted]&password=[redacted]&page=2",
            "an address hidden as %40 and a password with spaces in it are both masked whole",
        );
        assert_eq!(redact_query("search=hello+world"), "search=hello world");
    }

    #[test]
    fn a_credential_in_a_query_is_masked_by_any_part_of_its_name() {
        assert_eq!(
            redact_query("reset_token=abc&user_code=WXYZ&code=spent&state=nonce&page=2"),
            "reset_token=[redacted]&user_code=[redacted]&code=[redacted]&state=nonce&page=2",
            "the text rule's word boundary never falls after an underscore",
        );
    }

    #[test]
    fn an_authorization_header_loses_its_value() {
        assert_eq!(
            redact("request failed\nAuthorization: Bearer abc.def.ghi\nAccept: */*"),
            "request failed\nAuthorization: [redacted]\nAccept: */*"
        );
    }

    #[test]
    fn a_cookie_loses_its_value() {
        assert_eq!(
            redact("cookie: anubis_session=6b1f0c2a9d; theme=dark"),
            "cookie: [redacted]"
        );
    }

    #[test]
    fn a_bare_bearer_credential_is_masked() {
        assert_eq!(
            redact("sent Bearer 0123456789abcdef to the vendor"),
            "sent Bearer [redacted] to the vendor"
        );
    }

    #[test]
    fn a_password_in_a_connection_string_is_masked_and_the_host_survives() {
        assert_eq!(
            redact("could not connect to postgres://benchmark:hunter2@10.0.0.4:5432/benchmark"),
            "could not connect to postgres://benchmark:[redacted]@10.0.0.4:5432/benchmark"
        );
        assert_eq!(
            redact("could not reach redis://:hunter2@cache.internal:6379/0"),
            "could not reach redis://:[redacted]@cache.internal:6379/0",
            "a password-only URL names no user",
        );
    }

    #[test]
    fn secret_named_fields_are_masked_in_queries_and_in_json() {
        assert_eq!(
            redact("GET /callback?code=1&access_token=abc123&state=x"),
            "GET /callback?code=1&access_token=[redacted]&state=x"
        );
        assert_eq!(
            redact(r#"{"password": "hunter2", "user": "ada"}"#),
            r#"{"password": "[redacted]", "user": "ada"}"#
        );
    }

    #[test]
    fn vendor_keys_are_masked_wherever_they_appear() {
        for secret in [
            "ghp_0123456789abcdefghijABCDEFGHIJ",
            "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz",
            "sk-ant-oat01-Wc3pQ-example-token",
            "sk-proj-0123456789abcdefghijklmnop",
            "AIzaSyD-0123456789abcdefghijklmnopqrstu",
            "xoxb-123456789012-abcdefghij",
            "AKIAIOSFODNN7EXAMPLE",
        ] {
            let masked = redact(&format!("the vendor refused {secret} today"));
            assert_eq!(
                masked, "the vendor refused [redacted secret] today",
                "{secret} must be masked"
            );
        }
    }

    #[test]
    fn every_secret_the_framework_holds_or_mints_is_masked() {
        // One row per built-in pattern this module adds for the framework's own
        // secrets, each in the text a failure would quote it in.
        let cases = [
            // The session cookie, outside a Cookie header.
            (
                "anubis_session=Zk3Q9xW2pL8mN4vB7cR1tY6uI0oP5aS3dF8gH2jK4lM",
                "anubis_session=[redacted]",
            ),
            // OAuth access and refresh tokens, a device code, a PKCE verifier,
            // and the MFA challenge.
            (
                r#"{"access_token":"Zk3Q9xW2","refresh_token":"pL8mN4vB"}"#,
                r#"{"access_token":"[redacted]","refresh_token":"[redacted]"}"#,
            ),
            (
                "grant_type=device&device_code=Zk3Q9xW2pL8m",
                "grant_type=device&device_code=[redacted]",
            ),
            (
                "code_verifier=Zk3Q9xW2pL8mN4vB7c",
                "code_verifier=[redacted]",
            ),
            (
                r#"{"mfa_token": "Zk3Q9xW2pL8m", "code": "123456"}"#,
                r#"{"mfa_token": "[redacted]", "code": "123456"}"#,
            ),
            // Upload and download URL secrets.
            ("upload_token=Zk3Q9xW2pL8m", "upload_token=[redacted]"),
            ("download_token: Zk3Q9xW2pL8m", "download_token: [redacted]"),
            // Signed URLs, Google Cloud Storage's and AWS's.
            (
                "GET /b/o?X-Goog-Algorithm=GOOG4-RSA-SHA256&X-Goog-Credential=sa%2F20261209%2Fauto\
                 &X-Goog-Signature=8f1e2d3c4b5a&X-Goog-Expires=300",
                "GET /b/o?X-Goog-Algorithm=GOOG4-RSA-SHA256&X-Goog-Credential=[redacted]\
                 &X-Goog-Signature=[redacted]&X-Goog-Expires=300",
            ),
            (
                "PUT /k?X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20261209&X-Amz-Signature=9a8b7c6d",
                "PUT /k?X-Amz-Credential=[redacted]&X-Amz-Signature=[redacted]",
            ),
            // Stripe's keys, its webhook secret, and the framework's own
            // webhook signing secret.
            (
                "stripe refused sk_live_51Hx0123456789abcdef",
                "stripe refused [redacted secret]",
            ),
            (
                "stripe refused rk_test_51Hx0123456789abcdef",
                "stripe refused [redacted secret]",
            ),
            (
                "signed with whsec_Zk3Q9xW2pL8mN4vB7cR1tY6uI0oP5aS3dF8gH2jK4lM",
                "signed with [redacted secret]",
            ),
            // SMTP: credentials in the URL and an AUTH exchange.
            (
                "smtps://mailer:hunter22@smtp.example.com:465 refused",
                "smtps://mailer:[redacted]@smtp.example.com:465 refused",
            ),
            (
                "sent AUTH PLAIN AG1haWxlcgBodW50ZXIyMg== and was refused",
                "sent AUTH PLAIN [redacted] and was refused",
            ),
            // Chat webhook addresses a webhook endpoint or a staff channel holds.
            (
                "posting to https://hooks.slack.com/services/T0001/B0002/abcdefXYZ failed",
                "posting to https://hooks.slack.com/[redacted] failed",
            ),
            (
                "posting to https://discord.com/api/webhooks/123456/abcdefXYZ-_ failed",
                "posting to https://discord.com/api/webhooks/123456/[redacted] failed",
            ),
            // Cloudflare Turnstile, and the credentials by their names.
            (
                "turnstile refused 0x4AAAAAAABkMYinukE8nzYS_abc",
                "turnstile refused [redacted secret]",
            ),
            (
                "ANUBIS_SECRET_KEY=Zk3Q9xW2pL8mN4vB7cR1tY6uI0o= is malformed",
                "ANUBIS_SECRET_KEY=[redacted] is malformed",
            ),
            (
                "REPORTING_GITHUB_TOKEN: Zk3Q9xW2pL8m",
                "REPORTING_GITHUB_TOKEN: [redacted]",
            ),
            (
                "STRIPE_SECRET_KEY=Zk3Q9xW2pL8m STRIPE_WEBHOOK_SECRET=pL8mN4vB7cR1",
                "STRIPE_SECRET_KEY=[redacted] STRIPE_WEBHOOK_SECRET=[redacted]",
            ),
            (
                "TURNSTILE_SECRET_KEY=Zk3Q9xW2pL8m DKIM_PRIVATE_KEY=pL8mN4vB7cR1",
                "TURNSTILE_SECRET_KEY=[redacted] DKIM_PRIVATE_KEY=[redacted]",
            ),
            (
                "SMTP_URL=smtps://smtp.example.com:465 is unreachable",
                "SMTP_URL=[redacted] is unreachable",
            ),
            // A device's user code, which the person types.
            (
                "device_verification refused user_code=WXYZ-BCDF",
                "device_verification refused user_code=[redacted]",
            ),
        ];

        for (text, masked) in cases {
            assert_eq!(redact(text), masked, "{text}");
        }
    }

    #[test]
    fn an_application_pattern_is_masked_beside_the_frameworks() {
        let redaction = with_application_patterns();

        assert_eq!(
            redaction.redact(
                "the mailer refused xkeysib-0123456789abcdef0123456789abcdef-Zk3Q9xW2pL8mN4vB."
            ),
            "the mailer refused [redacted secret].",
            "a full stop after a key stays the sentence's",
        );
        assert_eq!(
            redaction
                .redact("the tracker refused ATATT3xFfGF0Zk3Q9xW2pL8mN4vB7cR1tY6uI0oP=ABCD1234"),
            "the tracker refused [redacted secret]",
        );
        assert_eq!(
            redaction.redact("POST https://hooks.example.com/services/T0/B0/Zk3Q9 answered 404"),
            "POST [redacted secret] answered 404",
        );
        assert_eq!(
            redaction.redact("X-Mailer-Key: Zk3Q9xW2pL8m\nAccept: */*"),
            "X-Mailer-Key: [redacted]\nAccept: */*",
        );
        assert_eq!(
            redaction.redact("vendor refused llm-0123456789abcdef0123456789abcdef"),
            "vendor refused [redacted secret]",
        );
        assert!(redaction.is_secret_name("x-mailer-key"));
        assert_eq!(
            redaction.redact_query("x-mailer-key=Zk3Q9&page=2"),
            "x-mailer-key=[redacted]&page=2",
        );

        // The framework's patterns still hold, and the process's are untouched.
        assert_eq!(
            redaction.redact("ghp_0123456789abcdefghijABCDEFGHIJ"),
            "[redacted secret]"
        );
        assert_eq!(
            redact("ATATT3xFfGF0Zk3Q9xW2pL8m"),
            "ATATT3xFfGF0Zk3Q9xW2pL8m"
        );
    }

    #[test]
    fn an_application_pattern_never_masks_a_mention_of_its_prefix() {
        let redaction = with_application_patterns();

        for text in [
            "mail keys start with xkeysib- and are 80 characters",
            "CATATTACK is not a token",
            "the ATATT prefix is a vendor's",
        ] {
            assert_eq!(redaction.redact(text), text);
        }
    }

    #[test]
    fn a_pattern_that_would_mask_ordinary_text_is_refused() {
        for prefix in ["sk", "my key", "----"] {
            assert_eq!(
                SecretPattern::prefixed(prefix).map(|_pattern| ()),
                Err(InvalidSecretPattern::Prefix),
                "{prefix:?} would mask ordinary text",
            );
        }
        for word in ["a", "id", "key"] {
            assert_eq!(
                SecretPattern::field(word).map(|_pattern| ()),
                Err(InvalidSecretPattern::FieldName),
                "{word:?} is a word ordinary text puts a colon after",
            );
        }
        assert_eq!(
            SecretPattern::field("").map(|_pattern| ()),
            Err(InvalidSecretPattern::FieldName),
        );
        assert_eq!(
            SecretPattern::field("x-key|.*").map(|_pattern| ()),
            Err(InvalidSecretPattern::FieldName),
        );
        for unbounded in ["mailer-key-", ".mailer-key", "_key"] {
            assert_eq!(
                SecretPattern::field(unbounded).map(|_pattern| ()),
                Err(InvalidSecretPattern::FieldName),
                "{unbounded} would mask nothing in text",
            );
        }
        for empty in ["a*", r"\b", r"x*\b", r"(?:\b|zzzzzzzz)", "(?:q|)"] {
            assert_eq!(
                SecretPattern::regex(empty).map(|_pattern| ()),
                Err(InvalidSecretPattern::MatchesEmpty),
                "{empty:?} can match an empty span",
            );
        }
        assert!(matches!(
            SecretPattern::regex("(unclosed"),
            Err(InvalidSecretPattern::Regex(_)),
        ));
    }

    #[test]
    fn an_escaped_secret_is_masked_after_decoding() {
        let redaction = with_application_patterns();

        assert_eq!(
            redact("GET /users/ada%40example.com answered 404"),
            "GET /users/[redacted email] answered 404",
            "an address percent-encoded in a path",
        );
        assert_eq!(
            redaction.redact(r#"{"key":"xkeysib\u002d0123456789abcdef"} refused"#),
            r#"{"key":"[redacted secret]"} refused"#,
            "a key JSON-escaped",
        );
        assert_eq!(
            redact(r#"{"url":"https:\/\/hooks.slack.com\/services\/T0\/B0\/abcdef"}"#),
            r#"{"url":"https:\/\/hooks.slack.com\/[redacted]"}"#,
            "a webhook whose every slash is escaped, its escapes outside the mask kept",
        );
        assert_eq!(
            redaction.redact("callback=xkeysib%252D0123456789abcdef"),
            "callback=[redacted secret]",
            "an escape escaped again",
        );
    }

    #[test]
    fn a_secret_split_across_encodings_is_masked() {
        let redaction = with_application_patterns();

        // Half percent-encoded, half JSON-escaped, and the rest as written:
        // decoded together, the run is one key.
        assert_eq!(
            redaction.redact(r"sent x%6Beysib\u002d0123%34567\x38abcdef to the mailer"),
            "sent [redacted secret] to the mailer",
        );
        assert_eq!(
            redact(r"no account for ada%2Elovelace\u0040example.com"),
            "no account for [redacted email]",
        );
    }

    #[test]
    fn a_secret_escaped_part_way_through_is_masked_whole() {
        // Masked as written first, each of these would lose its head to the
        // rule and keep the tail after its first escape.
        for (text, masked) in [
            (
                "sent Bearer abcdefgh%2Bijklmnopqrstuvwxyz0123 upstream",
                "sent Bearer [redacted] upstream",
            ),
            (
                "the vendor refused sk-ant-api03-abcdefghij%2Dklmnopqrstuv",
                "the vendor refused [redacted secret]",
            ),
            (
                "signed with whsec_Zk3Q9xW2pL8mN4vB%2F7cR1tY6uI0o",
                "signed with [redacted secret]",
            ),
            (
                "pushed with ghp_0123456789abcdefghij%41BCDEFGHIJ",
                "pushed with [redacted secret]",
            ),
        ] {
            assert_eq!(redact(text), masked, "{text}");
        }
    }

    #[test]
    fn decoding_adds_masks_and_never_removes_one() {
        // Decoded, each of these passwords holds a character the
        // URL-credential rule stops at, and the address rule would mask from
        // the password's tail to the host instead: the mask the text as
        // written has stays, and no address is read out of it.
        for (text, masked) in [
            (
                "could not connect to postgres://app:hunt%2Fer2@db.internal:5432/x",
                "could not connect to postgres://app:[redacted]@db.internal:5432/x",
            ),
            (
                "could not connect to postgres://app:hunt%20er2@db.internal:5432/x",
                "could not connect to postgres://app:[redacted]@db.internal:5432/x",
            ),
            (
                "relay smtp://mailer:se%2Fcret@smtp.example.com:587 refused",
                "relay smtp://mailer:[redacted]@smtp.example.com:587 refused",
            ),
            (
                "could not reach redis://:pa%2Fss@cache.internal:6379/0",
                "could not reach redis://:[redacted]@cache.internal:6379/0",
            ),
            (
                "broker amqps://user:p%2Fass@broker.internal:5671 refused",
                "broker amqps://user:[redacted]@broker.internal:5671 refused",
            ),
            // An address decoded out of the password, where the host stays
            // readable and the escapes outside the mask stay as written.
            (
                "could not connect to postgres://app:hun%40ter2@db.internal/x%2Fy",
                "could not connect to postgres://app:[redacted]@db.internal/x%2Fy",
            ),
        ] {
            assert_eq!(redact(text), masked, "{text}");
        }
    }

    #[test]
    fn a_secret_right_after_an_escape_is_masked() {
        // As written, each secret sits against an escape that hides the word
        // boundary its rule starts at (`%3D` for `=`, `%2F` for `/`, `%22` for
        // `"`); decoded, the boundary is there. The escape is beside the match,
        // never inside it.
        for (text, secret) in [
            (
                "redirect=https%3A%2F%2Fapi.example%2F%3Fkey%3Dsk-ant-api03-abcdefghijklmnopqrst",
                "abcdefghijklmnop",
            ),
            ("next=%2Fghp_AAAAAAAAAAAAAAAAAAAAAAAA", "AAAAAAAAAAAAAAAA"),
            (
                r"{\u0022t\u0022:\u0022eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcdefghijk\u0022}",
                "eyJzdWIiOiIxMjM0",
            ),
            ("q=%22sk_live_abcdefghijklmnop%22", "abcdefghijklmnop"),
            ("x%20AKIAABCDEFGHIJKLMNOP", "ABCDEFGHIJKLMNOP"),
            (
                "v%3DAIzaSyA0123456789abcdefghijklmnopqrs",
                "0123456789abcdef",
            ),
            ("日本%2Fsk-ant-api03-abcdefghijklmn", "abcdefghijklmn"),
            (r"\ud83dBearer abcdefghijkl", "abcdefghijkl"),
            (r"a=1\u0026password=hunter2", "hunter2"),
            ("x%26token=abcdef12", "abcdef12"),
            ("DATABASE_URL%3Dpostgres://app:hunter2@db:5432/x", "hunter2"),
            ("url=%22postgres://app:hunter2@localhost/x", "hunter2"),
            (
                "ada@example.com%2Fghp_AAAAAAAAAAAAAAAAAAAAAAAA",
                "AAAAAAAAAAAAAAAA",
            ),
            ("x%20AUTH PLAIN AGFkYQBodW50ZXIy", "AGFkYQBodW50ZXIy"),
            ("%22user_code: BCDF-GHJK", "BCDF-GHJK"),
        ] {
            let masked = redact(text);
            assert!(!masked.contains(secret), "{text} reads {masked}");
        }

        let redaction = with_application_patterns();
        assert_eq!(
            redaction.redact("q%3Dxkeysib-0123456789abcdef"),
            "q%3D[redacted secret]",
        );
        assert_eq!(
            redaction.redact("k%3Dllm-0123456789abcdef0123456789abcdef"),
            "k%3D[redacted secret]",
        );
        assert_eq!(
            redaction.redact("xkeysib-word%20is%20a%20prefix"),
            "xkeysib-word%20is%20a%20prefix",
            "a mention of the prefix stays, escapes around it or not",
        );
    }

    #[test]
    fn two_secrets_escaped_differently_are_both_masked_whole() {
        assert_eq!(
            redact("password=ab%22cdefgh Bearer abcdefgh%2Bijklmnopqrstuvwxyz"),
            "password=[redacted] Bearer [redacted]",
        );
        // Decoded, the quote would end the password at `hunter`; as written,
        // it is one value.
        assert_eq!(
            redact("login failed for password=hunter%22two&page=2"),
            "login failed for password=[redacted]&page=2",
        );
    }

    #[test]
    fn a_query_quoted_inside_a_query_is_read_as_one() {
        // Escaped separators are how a query carried inside another hides its
        // fields, so the decoded copy reads them as literal text would.
        assert_eq!(
            redact("redirect next=%2Fcallback%3Ftoken%3Dabc123def failed"),
            "redirect next=%2Fcallback%3Ftoken%3D[redacted] failed",
        );
    }

    #[test]
    fn text_decoding_masks_nothing_new_in_is_left_as_written() {
        assert_eq!(
            redact("token=abc%2Cdef path=%2Fhome"),
            "token=[redacted] path=%2Fhome",
        );
    }

    #[test]
    fn json_quoted_inside_json_is_masked_after_decoding() {
        assert_eq!(
            redact(r#"the body was "{\"password\":\"hunter2\",\"user\":\"ada\"}""#),
            r#"the body was "{\"password\":\"[redacted]\",\"user\":\"ada\"}""#,
        );
    }

    #[test]
    fn nothing_decoded_is_ever_written_out() {
        // A NUL, a line break, or a control character decoded beside an
        // address it reveals stays the escape it was written as, so nothing
        // here can fail a JSONB insert or break a line.
        assert_eq!(
            redact("org%00name\\u0085x%0A ada%40example.com"),
            "org%00name\\u0085x%0A [redacted email]",
        );
    }

    #[test]
    fn prose_around_a_secrets_name_stays_readable() {
        for text in [
            "the relay does not support AUTH LOGIN authentication",
            "webhooks are posted to https://hooks.slack.com/services/ by default",
            "the user_code: was missing",
            "the mfa_token: undefined",
            "AUTH PLAIN Credentials rejected",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn a_discord_webhook_naming_its_api_version_is_masked() {
        assert_eq!(
            redact("posting to https://discord.com/api/v10/webhooks/123456/abcdefXYZ-_ failed"),
            "posting to https://discord.com/api/v10/webhooks/123456/[redacted] failed",
        );
    }

    #[test]
    fn a_json_web_token_is_masked() {
        let token = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";

        assert_eq!(
            redact(&format!("session {token} expired")),
            "session [redacted secret] expired"
        );
    }

    #[test]
    fn a_private_key_is_masked_whole() {
        let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\nBKcwggSjAgEAAoIBAQC7\n-----END PRIVATE KEY-----";

        assert_eq!(
            redact(&format!("loaded {pem} from disk")),
            "loaded [redacted private key] from disk"
        );
    }

    #[test]
    fn an_email_address_is_always_masked() {
        assert_eq!(
            redact("no account for ada.lovelace+test@example.co.uk"),
            "no account for [redacted email]"
        );
    }

    #[test]
    fn text_with_escapes_and_no_secret_is_left_exactly_as_it_was() {
        // Each of these reaches a report verbatim today. Masking is the only
        // change redaction may make: an escape that decodes to nothing secret
        // stays as it was written, so a fault quoting it keeps its fingerprint.
        for text in [
            "GET /search?q=caf%C3%A9&page=2 answered 500",
            "disk 95% full while writing %s",
            r#"invalid JSON: {"name":"Ada\u0020L","note":"a\/b"} at line 1"#,
            r"failed to open C:\uploads\x41\report.json",
            "device poll answered expired_token: the code expired",
            "column \"user_session_id\" = $1 refused: invalid_token: unknown",
            "stripe answered 400 for /v1/customers/cus_Nffr2X%20 (signature: none)",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn ordinary_error_text_is_left_alone() {
        // Over-masking is its own failure: an issue whose text is all
        // brackets tells nobody what broke.
        for text in [
            "relation \"submissions\" does not exist",
            "TypeError: Cannot read properties of undefined (reading 'score')",
            "the token budget for today is spent",
            "connection refused (os error 111)",
            "GET /operator/llm-credentials/{id} answered 500",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    /// The most a request's head may hold under hyper's defaults, a request
    /// line with its query included: `DEFAULT_MAX_BUF_SIZE`, 8 KiB plus a
    /// hundred 4 KiB reads.
    const HTTP1_REQUEST_HEAD: usize = 8_192 + 4_096 * 100;

    /// How long masking a whole request head's worth of text may take.
    ///
    /// Far above what the work costs (well under a second in an unoptimized
    /// build on a loaded runner) and far below what masking that cost when
    /// every mask was laid in one at a time: over six seconds, for the same
    /// text, in the same build. The bound tells linear from quadratic, never a
    /// fast machine from a slow one.
    const LINEAR_BOUND: std::time::Duration = std::time::Duration::from_secs(3);

    #[test]
    fn a_query_past_the_limit_is_cut_after_its_last_whole_pair() {
        let query = format!("{}&token=abc123def", "page=2&".repeat(1_000));
        let masked = redact_query(&query);

        assert!(
            masked.ends_with("page=2&[cut]"),
            "{}",
            &masked[masked.len() - 40..]
        );
        assert!(masked.len() <= super::QUERY_LIMIT + "&[cut]".len());
        assert!(!masked.contains("abc123def"));
        assert_eq!(
            redact_query(&format!("blob={}", "x".repeat(4_096))),
            "[cut]",
            "a first pair past the limit is cut whole",
        );
    }

    #[test]
    fn a_query_at_the_http1_maximum_costs_what_its_first_two_kibibytes_cost() {
        // An unauthenticated request line, every pair an address to mask.
        let pair = "a=u%40e.co&";
        let query = pair.repeat(HTTP1_REQUEST_HEAD / pair.len());
        let started = std::time::Instant::now();
        let masked = redact_query(&query);
        let took = started.elapsed();

        assert!(masked.ends_with("&[cut]"));
        assert_eq!(
            masked.matches("[redacted email]").count(),
            super::QUERY_LIMIT / pair.len(),
            "the pairs inside the limit, and none after it",
        );
        assert!(took < LINEAR_BOUND, "took {took:?}");
    }

    #[test]
    fn masking_grows_with_the_text_not_with_its_masks_squared() {
        // Each address is a mask, as written in the first and decoded in the
        // second, so tens of thousands of masks are laid over each.
        for unit in ["a=u@e.co&", "a=u%40e.co&"] {
            let text = unit.repeat(HTTP1_REQUEST_HEAD / unit.len());
            let started = std::time::Instant::now();
            let masked = redact(&text);
            let took = started.elapsed();

            assert_eq!(
                masked.matches("[redacted email]").count(),
                HTTP1_REQUEST_HEAD / unit.len(),
                "{unit}",
            );
            assert!(took < LINEAR_BOUND, "{unit} took {took:?}");
        }
    }
}
