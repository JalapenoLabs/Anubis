//! The tools, skill, and resource the 2026-07-28 interaction suite drives.
//!
//! Each tool falls back the way the framework's documentation asks every tool
//! to when a client cannot do what the tool would prefer: a form it cannot
//! show is a refusal naming where to confirm instead, a page it cannot open is
//! a link in the answer, and a client without tasks is answered a status to
//! ask again for.

use anubis::mcp::{
    Elicitation, ElicitationMode, Elicited, InputRequests, Reply, Resource, Skill, Tool, ToolCall,
    ToolError,
};
use serde_json::json;

/// The supporting file of the suites' skill, which a client reads back.
pub const STYLE_GUIDE: &str = "# Style\n\nWrite notes in the present tense.\n";

/// The suites' skill's instructions, frontmatter first.
const NOTES_SKILL: &str = "---\nname: notes\ndescription: Keep notes with this server.\n---\n\n\
                           # Notes\n\nRead `references/style.md` before writing a note.\n";

/// Where the URL elicitation sends the person.
pub const KEYS_PAGE: &str = "http://127.0.0.1:3000/keys";

/// Writes a note once the person confirms it in a form.
pub fn confirm_note() -> Tool {
    Tool::new(
        "confirm_note",
        "Write a note once the person confirms it.",
        |call: ToolCall| async move {
            let written = match call.elicited("confirm") {
                Some(Elicited::Accepted(content)) => json!({
                    "written": call.arguments["text"],
                    "note": content["note"],
                    "carried": call.state(),
                }),
                Some(_) => json!({ "written": null }),
                None if !call.can_elicit(ElicitationMode::Form) => {
                    return Err(ToolError::new("Confirm the note on the site instead."));
                }
                None => {
                    let confirm = Elicitation::form(
                        "Write this note?",
                        json!({
                            "type": "object",
                            "properties": { "note": { "type": "string" } },
                            "required": ["note"],
                        }),
                    );
                    return Ok(InputRequests::new()
                        .elicit("confirm", confirm)
                        .state(json!({ "asked": true }))
                        .into());
                }
            };
            Ok(Reply::from(written))
        },
    )
    .input_schema(json!({
        "type": "object",
        "properties": { "text": { "type": "string" } },
        "required": ["text"],
    }))
    .requires("notes:write")
}

/// Connects a key the person enters on a page of this application.
pub fn connect_key() -> Tool {
    Tool::new(
        "connect_key",
        "Connect a key, entered on a page of this application.",
        |call: ToolCall| async move {
            if let Some(Elicited::Accepted(_)) = call.elicited("key") {
                return Ok(Reply::from(json!({ "connected": true })));
            }
            if !call.can_elicit(ElicitationMode::Url) {
                return Ok(json!({ "open": KEYS_PAGE }).into());
            }
            let page = Elicitation::url("Enter your key on the site.", KEYS_PAGE);
            Ok(InputRequests::new().elicit("key", page).into())
        },
    )
}

/// Writes a note that takes long enough to be a task.
pub fn long_note() -> Tool {
    Tool::new(
        "long_note",
        "Write a note that takes a while.",
        |call: ToolCall| async move {
            if !call.supports_tasks() {
                return Ok(Reply::from(json!({ "status": "queued" })));
            }
            let mut connection = call
                .pool
                .get()
                .await
                .map_err(|_error| ToolError::internal())?;
            Ok(call.start_task(&mut connection).await?.into())
        },
    )
}

/// The suites' skill: instructions and one supporting file.
pub fn notes_skill() -> Skill {
    Skill::new("notes", NOTES_SKILL).file("references/style.md", STYLE_GUIDE)
}

/// A resource beside the skill, which `resources/list` lists.
pub fn style_resource() -> Resource {
    Resource::text("notes://style", "style", STYLE_GUIDE).mime_type("text/markdown")
}
