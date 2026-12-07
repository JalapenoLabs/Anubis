//! What a tool answers when it succeeds: structured content, text, and links.
//!
//! Most tools answer one JSON value, and `Ok(json!(...))` is an [`Answer`]
//! already: the value goes out as the result's `structuredContent`, and its
//! serialized text as the first content block, which the specification asks
//! of a server for clients that predate structured content. A tool declaring
//! an [`output_schema`](super::Tool::output_schema) is held to it: the
//! framework checks the structured content against the schema before it
//! leaves, because the specification says a server MUST answer what its
//! schema promises, and an agent relies on that shape.
//!
//! A tool that hands back something too large or too private to carry in the
//! result, a download above all, answers a [`ResourceLink`] instead: a
//! short-lived URL the client fetches itself, never the bytes.

use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::Value;

/// A tool's successful answer.
///
/// ```ignore
/// let answer = anubis::mcp::Answer::structured(json!({ "sample": sample.slug }))
///     .link(
///         anubis::mcp::ResourceLink::new(signed_url, format!("{}.zip", sample.slug))
///             .mime_type("application/zip")
///             .description("The sample's bundle; the link lasts five minutes."),
///     );
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    structured: Option<Value>,
    content: Vec<Content>,
}

/// One block of an answer's unstructured content.
#[derive(Debug, Clone, PartialEq)]
enum Content {
    Text(String),
    Link(ResourceLink),
}

impl Answer {
    /// An answer carrying `value` as its structured content.
    ///
    /// The value's JSON is also sent as the first text block, for clients
    /// that read only `content`.
    #[must_use]
    pub fn structured(value: Value) -> Self {
        Self {
            structured: Some(value),
            content: Vec::new(),
        }
    }

    /// An answer of plain text and nothing structured.
    ///
    /// A tool declaring an output schema cannot answer this: its schema
    /// promises structured content.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            structured: None,
            content: vec![Content::Text(text.into())],
        }
    }

    /// Adds a link to something the client fetches itself.
    #[must_use]
    pub fn link(mut self, link: ResourceLink) -> Self {
        self.content.push(Content::Link(link));
        self
    }

    /// The structured content, when the answer carries one.
    pub(crate) fn structured_content(&self) -> Option<&Value> {
        self.structured.as_ref()
    }

    /// The protocol's result for this answer.
    pub(crate) fn into_result(self) -> CallToolResult {
        let mut result = match self.structured {
            Some(value) => CallToolResult::structured(value),
            None => CallToolResult::success(Vec::new()),
        };
        for block in self.content {
            result.content.push(match block {
                Content::Text(text) => ContentBlock::text(text),
                Content::Link(link) => ContentBlock::resource_link(link.into_resource()),
            });
        }
        result
    }
}

impl From<Value> for Answer {
    /// A JSON value is the structured content, which is what most tools answer.
    fn from(value: Value) -> Self {
        Self::structured(value)
    }
}

/// A link to something the client fetches itself, a `resource_link` block.
///
/// The URI is whatever the client should fetch: typically a short-lived signed
/// URL, so a download never rides through the result as bytes. The
/// specification does not promise a link appears in a resource listing, and
/// these never do.
///
/// ```
/// let link = anubis::mcp::ResourceLink::new(
///     "https://storage.example.com/bundle.zip?signature=abc",
///     "bundle.zip",
/// )
/// .mime_type("application/zip")
/// .size(48_213);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceLink {
    uri: String,
    name: String,
    title: Option<String>,
    description: Option<String>,
    mime_type: Option<String>,
    size: Option<u64>,
}

impl ResourceLink {
    /// A link to `uri`, named `name` for the program reading it.
    #[must_use]
    pub fn new(uri: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            name: name.into(),
            title: None,
            description: None,
            mime_type: None,
            size: None,
        }
    }

    /// Sets the name a person reads, when it differs from the program's.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets what the linked thing is, and anything the client should know
    /// before fetching it, such as how long the link lasts.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets the linked thing's media type.
    #[must_use]
    pub fn mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }

    /// Sets the linked thing's size in bytes.
    #[must_use]
    pub fn size(mut self, bytes: u64) -> Self {
        self.size = Some(bytes);
        self
    }

    fn into_resource(self) -> rmcp::model::Resource {
        let mut resource = rmcp::model::Resource::new(self.uri, self.name);
        if let Some(title) = self.title {
            resource = resource.with_title(title);
        }
        if let Some(description) = self.description {
            resource = resource.with_description(description);
        }
        if let Some(mime_type) = self.mime_type {
            resource = resource.with_mime_type(mime_type);
        }
        if let Some(bytes) = self.size {
            resource = resource.with_size(bytes);
        }
        resource
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Answer, ResourceLink};

    #[test]
    fn a_value_is_structured_content_with_its_text_first() {
        let result = Answer::from(json!({ "count": 2 })).into_result();
        let rendered = serde_json::to_value(&result).expect("a result serializes");

        assert_eq!(rendered["structuredContent"], json!({ "count": 2 }));
        assert_eq!(rendered["content"][0]["type"], "text");
        assert_eq!(rendered["content"][0]["text"], "{\"count\":2}");
        assert_eq!(rendered["isError"], false);
    }

    #[test]
    fn a_link_is_a_resource_link_block_after_the_text() {
        let result = Answer::structured(json!({ "sample": "uart" }))
            .link(
                ResourceLink::new("https://storage.example.com/uart.zip?sig=1", "uart.zip")
                    .title("UART bundle")
                    .description("Lasts five minutes.")
                    .mime_type("application/zip")
                    .size(1024),
            )
            .into_result();
        let rendered = serde_json::to_value(&result).expect("a result serializes");

        assert_eq!(
            rendered["content"][1],
            json!({
                "type": "resource_link",
                "uri": "https://storage.example.com/uart.zip?sig=1",
                "name": "uart.zip",
                "title": "UART bundle",
                "description": "Lasts five minutes.",
                "mimeType": "application/zip",
                "size": 1024,
            }),
        );
    }

    #[test]
    fn a_text_answer_carries_no_structured_content() {
        let result = Answer::text("Done.").into_result();
        let rendered = serde_json::to_value(&result).expect("a result serializes");

        assert!(rendered.get("structuredContent").is_none(), "{rendered}");
        assert_eq!(
            rendered["content"],
            json!([{ "type": "text", "text": "Done." }])
        );
    }
}
