//! What an endpoint serves besides tools: resources, and skills made of them.
//!
//! A **resource** is a URI with contents a client reads through
//! `resources/read`: a reference document, a schema, anything an agent reads
//! rather than calls. A **skill** (the Skills extension, SEP-2640) is a
//! `SKILL.md` and the files beside it, the instructions an agent follows to
//! use this server well, offered through `skills/list` and `skills/get` and
//! read file by file through `resources/read` at `skill://<name>/<path>`.
//!
//! Both are declared in Rust and compiled into the application, the way tools
//! are, so what an endpoint serves is a fact of the build:
//!
//! ```ignore
//! let registry = anubis::mcp::Registry::new("Acme", env!("CARGO_PKG_VERSION"))
//!     .skill(
//!         anubis::mcp::Skill::new("acme", include_str!("../skills/acme/SKILL.md"))
//!             .file("references/scoring.md", include_bytes!("../skills/acme/references/scoring.md")),
//!     )
//!     .resource(anubis::mcp::Resource::text("acme://rubric", "rubric", RUBRIC).mime_type("text/markdown"));
//! ```
//!
//! A client without the Skills extension still has the server's
//! `instructions` ([`super::Registry::instructions`]), which every client
//! reads, so a skill should add to them rather than replace them.
//!
//! # What a skill is held to
//!
//! A host verifies each file against the manifest `skills/list` publishes,
//! and refuses a skill that fails, so the framework computes the manifest
//! from the very bytes it serves and checks the rest when the skill is
//! registered: `SKILL.md` opens with YAML frontmatter naming the skill and
//! describing it, the name is one the Agent Skills specification allows, every
//! path stays inside the skill, and the whole stays within the extension's 512
//! files and 16 MiB. Each is a mistake in the application's own source,
//! caught the first time it boots.

use std::collections::BTreeMap;

use base64::Engine;
use rmcp::model::{ResourceContents, SKILL_MD, SkillFrontmatter, SkillResource, SkillResources};
use serde_json::{Map, Value};

/// The most files a skill may hold, `SKILL.md` included: the extension's own
/// bound, which every host must support.
const MAX_SKILL_FILES: usize = 512;

/// The most bytes a skill may hold in all, by the same rule.
const MAX_SKILL_BYTES: usize = 16 * 1024 * 1024;

/// One resource an endpoint serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    uri: String,
    name: String,
    title: Option<String>,
    description: Option<String>,
    mime_type: Option<String>,
    contents: Contents,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Contents {
    Text(String),
    Blob(Vec<u8>),
}

impl Resource {
    /// A text resource at `uri`, named `name` for the program reading it.
    #[must_use]
    pub fn text(uri: impl Into<String>, name: impl Into<String>, text: impl Into<String>) -> Self {
        Self::with_contents(uri.into(), name.into(), Contents::Text(text.into()))
    }

    /// A binary resource at `uri`, sent base64-encoded as the protocol asks.
    #[must_use]
    pub fn blob(
        uri: impl Into<String>,
        name: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> Self {
        Self::with_contents(uri.into(), name.into(), Contents::Blob(bytes.into()))
    }

    fn with_contents(uri: String, name: String, contents: Contents) -> Self {
        Self {
            uri,
            name,
            title: None,
            description: None,
            mime_type: None,
            contents,
        }
    }

    /// Sets the name a person reads.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets what the resource is, for a model deciding whether to read it.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets the resource's media type.
    #[must_use]
    pub fn mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }

    pub(crate) fn uri(&self) -> &str {
        &self.uri
    }

    /// The protocol's listing entry for this resource.
    pub(crate) fn listing(&self) -> rmcp::model::Resource {
        let mut listed = rmcp::model::Resource::new(self.uri.clone(), self.name.clone());
        if let Some(title) = &self.title {
            listed = listed.with_title(title.clone());
        }
        if let Some(description) = &self.description {
            listed = listed.with_description(description.clone());
        }
        if let Some(mime_type) = &self.mime_type {
            listed = listed.with_mime_type(mime_type.clone());
        }
        let size = match &self.contents {
            Contents::Text(text) => text.len(),
            Contents::Blob(bytes) => bytes.len(),
        };
        listed.with_size(u64::try_from(size).unwrap_or(u64::MAX))
    }

    /// The protocol's contents for this resource.
    pub(crate) fn contents(&self) -> ResourceContents {
        match &self.contents {
            Contents::Text(text) => ResourceContents::TextResourceContents {
                uri: self.uri.clone(),
                mime_type: self.mime_type.clone(),
                text: text.clone(),
                meta: None,
            },
            Contents::Blob(bytes) => ResourceContents::BlobResourceContents {
                uri: self.uri.clone(),
                mime_type: self.mime_type.clone(),
                blob: base64::engine::general_purpose::STANDARD.encode(bytes),
                meta: None,
            },
        }
    }
}

/// A skill: a `SKILL.md` and the files beside it, served under
/// `skill://<name>/`.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    name: String,
    frontmatter: SkillFrontmatter,
    /// Every file by its path inside the skill, `SKILL.md` included.
    files: BTreeMap<String, Vec<u8>>,
}

impl Skill {
    /// The skill `name`, whose instructions are `skill_md`.
    ///
    /// # Panics
    /// Panics when `skill_md` does not open with YAML frontmatter carrying a
    /// `name` equal to `name` and a `description`; see the module docs.
    #[must_use]
    pub fn new(name: impl Into<String>, skill_md: impl Into<String>) -> Self {
        let name = name.into();
        let skill_md = skill_md.into();
        let frontmatter = frontmatter(&skill_md)
            .unwrap_or_else(|problem| panic!("the skill {name:?}'s SKILL.md {problem}"));
        assert!(
            frontmatter.name == name,
            "the skill {name:?}'s SKILL.md names it {:?}; a skill's name is its directory's",
            frontmatter.name,
        );

        Self {
            name,
            frontmatter,
            files: BTreeMap::from([(SKILL_MD.to_owned(), skill_md.into_bytes())]),
        }
    }

    /// Adds a supporting file at `path` inside the skill, such as
    /// `references/checklist.md`.
    ///
    /// # Panics
    /// Panics when `path` is not a relative path of `[A-Za-z0-9._-]` segments
    /// without `.` or `..`, is `SKILL.md`, or was added already.
    #[must_use]
    pub fn file(mut self, path: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        let path = path.into();
        assert!(
            is_skill_path(&path) && path != SKILL_MD,
            "the skill {:?} cannot hold a file at {path:?}: a path is relative, of \
             [A-Za-z0-9._-] segments, and not SKILL.md",
            self.name,
        );
        assert!(
            self.files.insert(path.clone(), bytes.into()).is_none(),
            "the skill {:?} holds {path:?} twice",
            self.name,
        );
        self
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The URI of the file at `path` inside this skill.
    fn uri_of(&self, path: &str) -> String {
        format!("skill://{}/{path}", self.name)
    }

    /// The URI of this skill's `SKILL.md`, which names the skill.
    pub(crate) fn uri(&self) -> String {
        self.uri_of(SKILL_MD)
    }

    /// The protocol's entry for this skill, its manifest computed from the
    /// bytes it serves.
    ///
    /// # Panics
    /// Panics when the skill breaks a rule the extension sets, which
    /// [`super::Registry::skill`] checks once at registration.
    pub(crate) fn entry(&self) -> rmcp::model::Skill {
        let manifest = self
            .files
            .iter()
            .map(|(path, bytes)| SkillResource::from_bytes(self.uri_of(path), bytes))
            .collect();
        rmcp::model::Skill::new(
            self.uri(),
            self.frontmatter.clone(),
            SkillResources::Files(manifest),
        )
    }

    /// Checks the rules the extension sets that a file-by-file build cannot,
    /// answering the first one broken.
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.files.len() > MAX_SKILL_FILES {
            return Err(format!("holds more than {MAX_SKILL_FILES} files"));
        }
        let bytes: usize = self.files.values().map(Vec::len).sum();
        if bytes > MAX_SKILL_BYTES {
            return Err(format!("holds more than {MAX_SKILL_BYTES} bytes"));
        }
        self.entry().validate().map_err(|broken| broken.to_string())
    }

    /// The contents of the file `uri` names, when it is one of this skill's.
    ///
    /// Text is sent as text unless it holds a NUL, which a JSON string can
    /// carry but some hosts cannot, so the host verifies the same bytes either
    /// way.
    pub(crate) fn read(&self, uri: &str) -> Option<ResourceContents> {
        let path = uri.strip_prefix(&format!("skill://{}/", self.name))?;
        let bytes = self.files.get(path)?;
        let mime_type = Some(mime_type_of(path).to_owned());
        let contents = match std::str::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => ResourceContents::TextResourceContents {
                uri: uri.to_owned(),
                mime_type,
                text: text.to_owned(),
                meta: None,
            },
            _ => ResourceContents::BlobResourceContents {
                uri: uri.to_owned(),
                mime_type,
                blob: base64::engine::general_purpose::STANDARD.encode(bytes),
                meta: None,
            },
        };
        Some(contents)
    }
}

/// The YAML frontmatter `skill_md` opens with, or what is wrong with it.
fn frontmatter(skill_md: &str) -> Result<SkillFrontmatter, String> {
    let body = skill_md
        .strip_prefix("---\n")
        .or_else(|| skill_md.strip_prefix("---\r\n"))
        .ok_or("must open with a --- line and YAML frontmatter")?;
    let (yaml, _rest) = body
        .split_once("\n---")
        .ok_or("must close its frontmatter with a --- line")?;
    let fields: Map<String, Value> = serde_norway::from_str(yaml)
        .map_err(|error| format!("has frontmatter that is not a YAML mapping: {error}"))?;
    serde_json::from_value(Value::Object(fields))
        .map_err(|error| format!("must name the skill and describe it in its frontmatter: {error}"))
}

/// Whether `path` is a relative path inside a skill.
fn is_skill_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
}

/// The media type a skill file is served as, by its extension.
///
/// A host verifies bytes and reads text, so the type is a hint for showing
/// it; the few kinds a skill holds are named and everything else is bytes.
fn mime_type_of(path: &str) -> &'static str {
    let extension = path.rsplit_once('.').map(|(_stem, extension)| extension);
    match extension {
        Some("md") => "text/markdown",
        Some("txt") => "text/plain",
        Some("json") => "application/json",
        Some("yaml" | "yml") => "application/yaml",
        Some("py") => "text/x-python",
        Some("sh") => "text/x-shellscript",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Resource, Skill};

    const SKILL_MD: &str = "---\nname: code-review\ndescription: Review code using the team's checklist.\n---\n\n\
         # Code review\n\nRead `references/checklist.md`, then review the diff.\n";

    #[test]
    fn a_skill_publishes_a_manifest_of_the_bytes_it_serves() {
        let skill = Skill::new("code-review", SKILL_MD).file(
            "references/checklist.md",
            "# Review checklist\n\nCheck correctness, tests, and compatibility.\n",
        );
        assert_eq!(skill.check(), Ok(()));

        let entry = serde_json::to_value(skill.entry()).expect("an entry serializes");
        assert_eq!(entry["uri"], "skill://code-review/SKILL.md");
        assert_eq!(entry["frontmatter"]["name"], "code-review");
        // The extension's own worked example, byte for byte.
        assert_eq!(
            entry["resources"][1],
            json!({
                "uri": "skill://code-review/references/checklist.md",
                "digest": "sha256:dbab2de7bf7db9cc95cb6ce681c3690b26184db39f75b958a0287ca6d9e24e20",
                "size": 65,
            }),
        );

        let read = serde_json::to_value(
            skill
                .read("skill://code-review/references/checklist.md")
                .expect("a file of the skill"),
        )
        .expect("contents serialize");
        assert_eq!(read["mimeType"], "text/markdown");
        assert!(
            skill
                .read("skill://code-review/references/other.md")
                .is_none()
        );
        assert!(skill.read("skill://other/SKILL.md").is_none());
    }

    #[test]
    #[should_panic(expected = "names it")]
    fn a_skill_is_named_by_its_frontmatter() {
        let _skill = Skill::new("review", SKILL_MD);
    }

    #[test]
    #[should_panic(expected = "must open with a --- line")]
    fn a_skill_without_frontmatter_is_a_bug() {
        let _skill = Skill::new("review", "# Review\n");
    }

    #[test]
    #[should_panic(expected = "cannot hold a file")]
    fn a_skill_file_stays_inside_the_skill() {
        let _skill = Skill::new("code-review", SKILL_MD).file("../secrets.md", "nope");
    }

    #[test]
    fn a_resource_lists_its_size_and_reads_as_text_or_base64() {
        let text =
            Resource::text("acme://rubric", "rubric", "# Rubric\n").mime_type("text/markdown");
        let listed = serde_json::to_value(text.listing()).expect("serializes");
        assert_eq!(listed["size"], 9);
        assert_eq!(listed["mimeType"], "text/markdown");

        let blob = Resource::blob("acme://logo", "logo", vec![0_u8, 1, 2]);
        let read = serde_json::to_value(blob.contents()).expect("serializes");
        assert_eq!(read["blob"], "AAEC");
    }
}
