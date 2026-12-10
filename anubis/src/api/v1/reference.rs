//! The human-readable API reference at `/api/v1/docs`.
//!
//! The page is the version's OpenAPI document rendered by
//! [Scalar](https://scalar.com), whose bundle loads from jsDelivr. A page
//! that runs a third party's script is only as safe as that script, so the
//! bundle is **pinned to one exact release and held to a subresource
//! integrity hash**: the browser refuses a byte that differs from what was
//! reviewed, whatever the CDN serves, and the page's content security policy
//! names that one file rather than the whole CDN. An application that would
//! rather not publish the page turns it off with
//! [`Options::without_reference`](super::Options::without_reference).
//!
//! # Moving the pin
//!
//! Change [`SCALAR_VERSION`] and [`SCALAR_INTEGRITY`] together, in one change:
//!
//! ```sh
//! curl -s https://cdn.jsdelivr.net/npm/@scalar/api-reference@<version>/dist/browser/standalone.js \
//!   | openssl dgst -sha384 -binary | openssl base64 -A
//! ```
//!
//! and check that the file is byte for byte the one the npm tarball of that
//! version holds, then load the page in a browser: a hash that does not match
//! is a blank page, which no test here can see.

use axum::http::HeaderValue;
use utoipa::openapi::OpenApi;

use crate::server::api_reference_policy;

/// The release of `@scalar/api-reference` the page loads.
const SCALAR_VERSION: &str = "1.87.1";

/// The SHA-384 of [`SCALAR_VERSION`]'s `dist/browser/standalone.js`, as a
/// subresource integrity value.
///
/// Taken from the file jsDelivr serves and checked against the same file in
/// the version's npm tarball, which the registry's own integrity hash covers.
const SCALAR_INTEGRITY: &str =
    "sha384-YfnkC9iq1snsT68j3AW/rvMG5aX/CARjtg3Tou/l5rhf1PlV3S0vObPxeocU4ksK";

/// The rendered page and the policy it is served under.
#[derive(Debug, Clone)]
pub(super) struct Reference {
    pub(super) html: String,
    pub(super) policy: HeaderValue,
}

impl Reference {
    /// Renders `document`'s reference page once, for every reader.
    pub(super) fn render(document: &OpenApi) -> Self {
        let script = format!(
            "https://cdn.jsdelivr.net/npm/@scalar/api-reference@{SCALAR_VERSION}/dist/browser/standalone.js"
        );
        let html = format!(
            "<!doctype html>\n\
             <html lang=\"en\">\n\
             <head>\n\
             <meta charset=\"utf-8\">\n\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
             <title>{title}</title>\n\
             </head>\n\
             <body>\n\
             <script id=\"api-reference\" type=\"application/json\">{spec}</script>\n\
             <script src=\"{script}\" integrity=\"{SCALAR_INTEGRITY}\" crossorigin=\"anonymous\"></script>\n\
             </body>\n\
             </html>\n",
            title = escape_html(&document.info.title),
            spec = embeddable_json(document),
        );

        Self {
            html,
            policy: api_reference_policy(&script),
        }
    }
}

/// `document` as JSON that cannot end the `<script>` element holding it.
///
/// `<`, `>`, and `&` only ever appear inside a JSON string, where each may be
/// written as a `\u` escape that parses back to the same character, so a
/// description holding `</script>` stays text.
fn embeddable_json(document: &OpenApi) -> String {
    serde_json::to_string(document)
        .expect("an OpenAPI document serializes")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

/// `text` with every character that could start markup escaped.
fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use utoipa::openapi::{InfoBuilder, OpenApiBuilder};

    use super::{Reference, SCALAR_INTEGRITY, SCALAR_VERSION};

    fn document(title: &str, description: &str) -> utoipa::openapi::OpenApi {
        OpenApiBuilder::new()
            .info(
                InfoBuilder::new()
                    .title(title)
                    .version("1")
                    .description(Some(description))
                    .build(),
            )
            .build()
    }

    #[test]
    fn the_page_loads_one_pinned_file_held_to_its_hash() {
        let reference = Reference::render(&document("Acme API", "Things."));
        let script = format!(
            "https://cdn.jsdelivr.net/npm/@scalar/api-reference@{SCALAR_VERSION}/dist/browser/standalone.js"
        );

        assert!(
            reference.html.contains(&format!(
                r#"<script src="{script}" integrity="{SCALAR_INTEGRITY}" crossorigin="anonymous"></script>"#
            )),
            "{}",
            reference.html,
        );
        let policy = reference.policy.to_str().expect("the policy is ASCII");
        assert!(
            policy.contains(&format!("script-src 'self' {script};")),
            "the policy names the one file the page loads: {policy}",
        );
        assert!(
            !policy.contains("https://cdn.jsdelivr.net;"),
            "and never the whole CDN: {policy}"
        );
        assert!(!policy.contains("unsafe-eval"), "{policy}");
        assert!(reference.html.contains("<title>Acme API</title>"));
    }

    #[test]
    fn a_document_cannot_close_the_element_that_holds_it() {
        let reference = Reference::render(&document(
            "<b>Acme</b> & co",
            "Ends early: </script><script>alert(1)</script>",
        ));

        assert_eq!(
            reference.html.matches("</script>").count(),
            2,
            "only the page's own two scripts close: {}",
            reference.html,
        );
        assert!(
            reference
                .html
                .contains("<title>&lt;b&gt;Acme&lt;/b&gt; &amp; co</title>")
        );

        // What the browser hands Scalar still parses to the document as written.
        let (_before, rest) = reference
            .html
            .split_once(r#"type="application/json">"#)
            .expect("the document is embedded");
        let (embedded, _after) = rest.split_once("</script>").expect("and closed");
        let parsed: serde_json::Value = serde_json::from_str(embedded).expect("it is JSON");
        assert_eq!(
            parsed["info"]["description"],
            "Ends early: </script><script>alert(1)</script>"
        );
    }
}
