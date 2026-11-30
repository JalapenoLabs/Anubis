//! The protected resources this server issues tokens for.
//!
//! A protected resource (RFC 9728) is one MCP endpoint and the scopes a person
//! may grant a client there. Most applications serve one, `/mcp`, which is what
//! [`super::Server::new`] declares. An application that serves a second
//! endpoint to a different audience, an operator console beside the public
//! one, declares each with its own scopes through
//! [`super::Server::with_resources`]:
//!
//! - **Every token is bound to exactly one resource** (RFC 8707), and a token
//!   for one is refused at another exactly like an unknown one, which is the
//!   audience check the MCP authorization specification requires.
//! - **Each resource publishes its own metadata**, at the well-known path RFC
//!   9728 builds from its own path, so a client discovers the scopes of the
//!   endpoint it was given and no other.
//! - **The consent screen lists only the scopes of the resource asked for**, so
//!   a person approving the public endpoint is never shown the operator's
//!   scopes, and the reverse.
//!
//! # Why every endpoint lives under `/mcp`
//!
//! `/mcp` is a reserved prefix (an unknown path under it answers a JSON `404`
//! rather than the SPA), and the starter's development proxy forwards it to the
//! backend. Holding every resource to `/mcp` or a path beneath it keeps both
//! true of every endpoint without a second list somebody has to remember to
//! extend.

use url::Url;

use crate::oauth_server::Scopes;

/// The path of the default resource, and the prefix every other one lives under.
///
/// [`super::Server::new`] declares the one resource most applications serve
/// here; see the module docs for why every other one is beneath it.
pub const RESOURCE_PATH: &str = "/mcp";

/// The longest resource path the framework accepts.
///
/// A path is copied into the metadata document's URL, every challenge, and
/// every grant row, so it is bounded; real endpoint paths are a few segments.
const MAX_RESOURCE_PATH_LENGTH: usize = 128;

/// One MCP endpoint a client may be granted, and the scopes it offers.
///
/// ```
/// use anubis::oauth_server::{ProtectedResource, Scopes};
///
/// let operator = ProtectedResource::new(
///     "/mcp/operator",
///     Scopes::new().scope("console:read", "Read the operator console as you"),
/// );
/// assert_eq!(operator.path(), "/mcp/operator");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedResource {
    path: String,
    scopes: Scopes,
}

impl ProtectedResource {
    /// Declares the endpoint at `path`, offering `scopes`.
    ///
    /// # Panics
    /// Panics when `path` is not [`RESOURCE_PATH`] or a path beneath it made of
    /// unreserved URL characters (`[A-Za-z0-9._~-]` between single slashes, no
    /// trailing slash, no `.` or `..` segment), or is longer than 128
    /// characters. A bad path is a mistake in the application's own source,
    /// caught the first time it boots.
    #[must_use]
    pub fn new(path: impl Into<String>, scopes: Scopes) -> Self {
        let path = path.into();
        assert!(
            is_endpoint_path(&path),
            "resource path {path:?} must be {RESOURCE_PATH} or a path beneath it of \
             [A-Za-z0-9._~-] segments, at most {MAX_RESOURCE_PATH_LENGTH} characters",
        );
        Self { path, scopes }
    }

    /// The endpoint's path, such as `/mcp/operator`.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The scopes a person may grant a client on this endpoint.
    #[must_use]
    pub fn scopes(&self) -> &Scopes {
        &self.scopes
    }
}

/// A declared resource, placed at this deployment's origin.
#[derive(Debug, Clone)]
pub(crate) struct Protected {
    /// What the application declared.
    pub(crate) declared: ProtectedResource,
    /// The resource identifier every token for it is bound to,
    /// `<issuer><path>`.
    pub(crate) url: String,
}

impl Protected {
    pub(crate) fn new(issuer: &str, declared: ProtectedResource) -> Self {
        let url = format!("{issuer}{}", declared.path);
        Self { declared, url }
    }

    /// Where RFC 9728 places this resource's metadata: the well-known prefix
    /// inserted between the origin and the resource's path.
    pub(crate) fn metadata_url(&self, issuer: &str) -> String {
        format!("{issuer}{}", metadata_path(&self.declared.path))
    }

    /// Whether a client's `resource` parameter names this resource.
    ///
    /// Compared after parsing, so the uppercase scheme or host the MCP
    /// specification says to accept still matches, and a trailing slash is
    /// forgiven; anything else is another resource.
    pub(crate) fn is_named_by(&self, presented: &str) -> bool {
        Url::parse(presented).is_ok_and(|url| {
            url.fragment().is_none() && url.as_str().trim_end_matches('/') == self.url
        })
    }
}

/// The path of a resource's metadata document, RFC 9728 section 3.1.
pub(crate) fn metadata_path(resource_path: &str) -> String {
    format!("/.well-known/oauth-protected-resource{resource_path}")
}

/// Whether `path` is [`RESOURCE_PATH`] or a well-formed path beneath it.
fn is_endpoint_path(path: &str) -> bool {
    if path == RESOURCE_PATH {
        return true;
    }
    let Some(beneath) = path
        .strip_prefix(RESOURCE_PATH)
        .and_then(|rest| rest.strip_prefix('/'))
    else {
        return false;
    };

    path.len() <= MAX_RESOURCE_PATH_LENGTH
        && beneath.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~' | b'-')
                })
        })
}

#[cfg(test)]
mod tests {
    use super::{Protected, ProtectedResource, is_endpoint_path, metadata_path};
    use crate::oauth_server::Scopes;

    #[test]
    fn an_endpoint_lives_at_or_beneath_the_mcp_prefix() {
        for accepted in [
            "/mcp",
            "/mcp/operator",
            "/mcp/v2.operator",
            "/mcp/a/b-c_d~e",
        ] {
            assert!(is_endpoint_path(accepted), "{accepted}");
        }
        for refused in [
            "",
            "/",
            "/operator",
            "/mcpx",
            "/mcp/",
            "/mcp//operator",
            "/mcp/operator/",
            "/mcp/../oauth",
            "/mcp/./operator",
            "/mcp/oper ator",
            "/mcp/operator?x=1",
            "/mcp/operator#x",
            "/mcp/%2e%2e",
        ] {
            assert!(!is_endpoint_path(refused), "{refused:?}");
        }
        assert!(!is_endpoint_path(&format!("/mcp/{}", "a".repeat(124))));
    }

    #[test]
    #[should_panic(expected = "must be /mcp or a path beneath it")]
    fn a_resource_outside_the_prefix_is_a_bug() {
        let _resource = ProtectedResource::new("/operator-mcp", Scopes::new());
    }

    #[test]
    fn a_resource_is_placed_at_the_origin_with_its_metadata_beside_the_well_known_prefix() {
        let issuer = "https://app.example.com";
        let protected = Protected::new(
            issuer,
            ProtectedResource::new("/mcp/operator", Scopes::new()),
        );

        assert_eq!(protected.url, "https://app.example.com/mcp/operator");
        assert_eq!(
            protected.metadata_url(issuer),
            "https://app.example.com/.well-known/oauth-protected-resource/mcp/operator",
        );
        assert_eq!(
            metadata_path("/mcp"),
            "/.well-known/oauth-protected-resource/mcp"
        );
    }

    #[test]
    fn a_resource_is_named_in_any_case_and_with_a_trailing_slash_but_not_by_a_neighbour() {
        let protected = Protected::new(
            "https://app.example.com",
            ProtectedResource::new("/mcp/operator", Scopes::new()),
        );

        assert!(protected.is_named_by("https://app.example.com/mcp/operator"));
        assert!(protected.is_named_by("HTTPS://APP.EXAMPLE.COM/mcp/operator"));
        assert!(protected.is_named_by("https://app.example.com/mcp/operator/"));
        assert!(!protected.is_named_by("https://app.example.com/mcp"));
        assert!(!protected.is_named_by("https://app.example.com/mcp/operator/x"));
        assert!(!protected.is_named_by("https://app.example.com/mcp/OPERATOR"));
        assert!(!protected.is_named_by("https://app.example.com/mcp/operator#x"));
    }
}
