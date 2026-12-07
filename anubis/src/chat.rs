//! Messages for chat services: one neutral message, rendered for Discord or Slack.
//!
//! An event that should reach a person's channel is written once, as a
//! [`ChatMessage`]: a title, an optional body, a few named fields, an optional
//! link, and a [`Tone`]. [`ChatMessage::to_discord`] renders it as a Discord
//! webhook body carrying one embed, and [`ChatMessage::to_slack`] as a Slack
//! incoming-webhook body in Block Kit. Outgoing webhooks in the Discord and
//! Slack formats are built on it, and so is anything else that posts to a chat
//! channel, so an event's renderer is written once and serves every
//! destination.
//!
//! ```
//! use anubis::chat::{ChatMessage, Tone};
//!
//! let message = ChatMessage::new("Server started")
//!     .body("Survival world is up and taking players.")
//!     .field("Players", "0 / 20")
//!     .link("https://example.com/servers/42")
//!     .tone(Tone::Success);
//!
//! let discord = message.to_discord();
//! assert_eq!(discord["embeds"][0]["title"], "Server started");
//! let slack = message.to_slack();
//! assert_eq!(slack["text"], "Server started");
//! ```
//!
//! # Untrusted text
//!
//! Every string in a message is plain text, and much of it comes from people
//! the channel's owner does not control: a player's name, a line of chat. Each
//! renderer therefore makes the text inert for its service before it is sent:
//!
//! - **Discord**: markdown and link punctuation is backslash-escaped, so a
//!   name cannot become a masked link or a formatted block, and
//!   `allowed_mentions` is empty, which Discord documents as suppressing every
//!   mention. The message carries only an embed, never `content`.
//! - **Slack**: `&`, `<`, and `>` become HTML entities, the escaping Slack
//!   documents for its control characters, so no text becomes a link or a
//!   `<!channel>` mention, and every text object is `verbatim`, which turns off
//!   Slack's automatic linking of URLs and channel names.
//!
//! # Limits
//!
//! Both services refuse a message past their limits rather than trimming it,
//! so every piece is cut to fit before it is escaped and measured after:
//! a title of [`TITLE_LIMIT`] characters, a body of [`BODY_LIMIT`], at most
//! [`MAX_FIELDS`] fields of [`FIELD_NAME_LIMIT`] and [`FIELD_VALUE_LIMIT`], and
//! a link of [`LINK_LIMIT`]. Ten fields is Slack's ceiling for a section, and
//! the sum of every cap stays inside the 6,000 characters Discord allows one
//! message's embeds. A field with a blank name or value is dropped, because
//! Discord refuses the whole message over one.

use serde_json::{Value as JsonValue, json};
use url::Url;

/// The most characters a title keeps, which is Discord's embed title limit.
pub const TITLE_LIMIT: usize = 256;

/// The most characters a body keeps, once escaped.
///
/// Chosen so a full message stays inside Discord's 6,000 characters across one
/// embed: 256 for the title, 1,700 for the body, and ten fields of 400.
pub const BODY_LIMIT: usize = 1_700;

/// The most fields a message carries, which is Slack's limit for one section.
pub const MAX_FIELDS: usize = 10;

/// The most characters a field's name keeps, once escaped.
pub const FIELD_NAME_LIMIT: usize = 100;

/// The most characters a field's value keeps, once escaped.
pub const FIELD_VALUE_LIMIT: usize = 300;

/// The longest link a message keeps.
///
/// Slack holds a section's text to 3,000 characters, and the linked title is
/// one section: a link of this length plus the longest escaped title and the
/// link's own syntax stays inside it. Discord's embed URLs are shorter than
/// that in practice anyway.
pub const LINK_LIMIT: usize = 2_000;

/// What a blank title reads as, since both services need some text to show.
const UNTITLED: &str = "Notification";

/// What a truncated piece of text ends with.
const ELLIPSIS: char = '…';

/// How a message should read at a glance.
///
/// Discord colours the embed's edge with it. Block Kit has no colour, so a
/// Slack message carries the tone in nothing but its words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    /// Something happened; nobody needs to act.
    #[default]
    Info,
    /// Something went right: a start, a completed backup.
    Success,
    /// Something is at risk and may need a look.
    Warning,
    /// Something failed and needs a person.
    Danger,
}

impl Tone {
    /// The colour Discord draws the embed's edge in, from Discord's own palette.
    #[must_use]
    pub const fn discord_color(self) -> u32 {
        match self {
            Self::Info => 0x0058_65F2,
            Self::Success => 0x0057_F287,
            Self::Warning => 0x00FE_E75C,
            Self::Danger => 0x00ED_4245,
        }
    }
}

/// One named value shown beside a message's body.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChatField {
    name: String,
    value: String,
}

/// A message for a chat channel, written once and rendered per service.
///
/// See the [module documentation](self) for how each service receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct ChatMessage {
    title: String,
    body: Option<String>,
    fields: Vec<ChatField>,
    link: Option<Url>,
    tone: Tone,
}

impl ChatMessage {
    /// A message headed `title`, with nothing else yet.
    ///
    /// A blank title reads as "Notification": Slack refuses an empty section
    /// and Discord an empty embed, and a renderer is fed from payloads that
    /// may hold anything.
    pub fn new(title: impl Into<String>) -> Self {
        let mut title = title.into();
        if title.trim().is_empty() {
            tracing::debug!("a chat message was given a blank title; it reads as {UNTITLED:?}");
            UNTITLED.clone_into(&mut title);
        }

        Self {
            title,
            body: None,
            fields: Vec::new(),
            link: None,
            tone: Tone::default(),
        }
    }

    /// Sets the text under the title. Blank text leaves the body empty.
    pub fn body(mut self, body: impl Into<String>) -> Self {
        let body = body.into();
        self.body = if body.trim().is_empty() {
            None
        } else {
            Some(body)
        };
        self
    }

    /// Adds a named value. A blank name or value, or a field past [`MAX_FIELDS`], is dropped.
    ///
    /// Discord requires both halves of a field and refuses the whole message
    /// over one that is empty, so an empty `description` in a payload would
    /// otherwise lose every event shaped like it.
    pub fn field(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let (name, value) = (name.into(), value.into());
        if name.trim().is_empty() || value.trim().is_empty() {
            tracing::debug!(
                chat.field.name = %name,
                "a chat message field needs a name and a value; dropping {{chat.field.name}}",
            );
            return self;
        }
        if self.fields.len() >= MAX_FIELDS {
            tracing::debug!(
                chat.field.name = %name,
                "a chat message already holds its {MAX_FIELDS} fields; dropping {{chat.field.name}}",
            );
            return self;
        }

        self.fields.push(ChatField { name, value });
        self
    }

    /// Makes the title a link to `url`, which must be `http` or `https`.
    ///
    /// Anything else, or a link past [`LINK_LIMIT`] characters, is left out
    /// with a warning, because a renderer is fed from event payloads and a bad
    /// link is no reason to lose the message.
    pub fn link(mut self, url: &str) -> Self {
        match Url::parse(url) {
            Ok(parsed)
                if matches!(parsed.scheme(), "http" | "https")
                    && slack_link_target(&parsed).chars().count() <= LINK_LIMIT =>
            {
                self.link = Some(parsed);
            }
            _ => {
                tracing::warn!(
                    chat.link = %url,
                    "a chat message link must be an http or https URL of at most \
                     {LINK_LIMIT} characters; leaving {{chat.link}} out",
                );
            }
        }
        self
    }

    /// Sets how the message reads at a glance.
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// The title, as the message was given it, before any escaping.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Passes every piece of text through `transform`: title, body, fields, and link.
    ///
    /// For masking what a message may not carry before it leaves, such as the
    /// redaction every staff channel message passes through. A title the
    /// transform leaves blank reads as "Notification", a field left blank is
    /// dropped, and a link the transform changed is checked again as
    /// [`ChatMessage::link`] checks one, and left out when it no longer passes.
    pub fn map_text(self, transform: impl Fn(&str) -> String) -> Self {
        let mut mapped = Self::new(transform(&self.title)).tone(self.tone);
        if let Some(body) = &self.body {
            mapped = mapped.body(transform(body));
        }
        for field in &self.fields {
            mapped = mapped.field(transform(&field.name), transform(&field.value));
        }
        if let Some(link) = &self.link {
            mapped = mapped.link(&transform(link.as_str()));
        }
        mapped
    }

    /// Renders the body of a Discord webhook call: one embed, no mentions.
    ///
    /// `allowed_mentions` with an empty `parse` list is Discord's documented
    /// way to suppress every mention in a message, and the text sits in an
    /// embed rather than in `content`, so nothing a player typed pings anyone.
    #[must_use]
    pub fn to_discord(&self) -> JsonValue {
        let mut embed = json!({
            "title": fit(&self.title, TITLE_LIMIT, escape_discord),
            "color": self.tone.discord_color(),
        });

        if let Some(body) = &self.body {
            embed["description"] = json!(fit(body, BODY_LIMIT, escape_discord));
        }
        if let Some(link) = &self.link {
            embed["url"] = json!(link.as_str());
        }
        if !self.fields.is_empty() {
            let fields: Vec<JsonValue> = self
                .fields
                .iter()
                .map(|field| {
                    json!({
                        "name": fit(&field.name, FIELD_NAME_LIMIT, escape_discord),
                        "value": fit(&field.value, FIELD_VALUE_LIMIT, escape_discord),
                        "inline": true,
                    })
                })
                .collect();
            embed["fields"] = json!(fields);
        }

        json!({
            "embeds": [embed],
            "allowed_mentions": { "parse": [] },
        })
    }

    /// Renders the body of a Slack incoming-webhook call in Block Kit.
    ///
    /// The title is the first section, in bold and linked when the message has
    /// a link; the body and the fields follow. The top-level `text` repeats the
    /// title, because Slack's mobile notifications read nothing else.
    #[must_use]
    pub fn to_slack(&self) -> JsonValue {
        let title = fit(&self.title, TITLE_LIMIT, escape_slack);
        let heading = match &self.link {
            Some(link) => format!("*<{}|{title}>*", slack_link_target(link)),
            None => format!("*{title}*"),
        };

        let mut blocks = vec![section(&heading)];
        if let Some(body) = &self.body {
            blocks.push(section(&fit(body, BODY_LIMIT, escape_slack)));
        }
        if !self.fields.is_empty() {
            let fields: Vec<JsonValue> = self
                .fields
                .iter()
                .map(|field| {
                    mrkdwn(&format!(
                        "*{}*\n{}",
                        fit(&field.name, FIELD_NAME_LIMIT, escape_slack),
                        fit(&field.value, FIELD_VALUE_LIMIT, escape_slack),
                    ))
                })
                .collect();
            blocks.push(json!({ "type": "section", "fields": fields }));
        }

        json!({
            "text": title,
            "blocks": blocks,
        })
    }
}

/// A Block Kit section holding one piece of text.
fn section(text: &str) -> JsonValue {
    json!({ "type": "section", "text": mrkdwn(text) })
}

/// A Block Kit `mrkdwn` text object with automatic linking turned off.
///
/// `verbatim` stops Slack turning bare URLs and channel names into links; the
/// escaping already applied stops everything written in `<...>` syntax.
fn mrkdwn(text: &str) -> JsonValue {
    json!({ "type": "mrkdwn", "text": text, "verbatim": true })
}

/// The target of a Slack `<url|text>` link, with the link's own syntax encoded.
///
/// A parsed URL can still hold `|` and, in some positions, `<` or `>`, any of
/// which would end the link early. Percent-encoding them changes nothing a
/// browser resolves.
fn slack_link_target(link: &Url) -> String {
    link.as_str()
        .replace('|', "%7C")
        .replace('<', "%3C")
        .replace('>', "%3E")
}

/// Escapes one character for Discord markdown.
///
/// Every character Discord's markdown or its links read is backslash-escaped,
/// which Discord renders as the character itself: emphasis, code, quotes,
/// headings, lists, masked links, mentions, and the colon an autolink or an
/// emoji shortcode starts from.
fn escape_discord(character: char, escaped: &mut String) {
    if matches!(
        character,
        '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '<' | '[' | ']' | '(' | ')' | '#' | '-' | ':'
    ) {
        escaped.push('\\');
    }
    escaped.push(character);
}

/// Escapes one character for Slack `mrkdwn`: its three control characters as entities.
fn escape_slack(character: char, escaped: &mut String) {
    match character {
        '&' => escaped.push_str("&amp;"),
        '<' => escaped.push_str("&lt;"),
        '>' => escaped.push_str("&gt;"),
        other => escaped.push(other),
    }
}

/// Escapes `text` and cuts it to at most `limit` characters.
///
/// Measured after escaping, because the services count what they receive and
/// an escape can double a character. A cut keeps whole escaped characters, so
/// it never leaves half an entity or a dangling backslash, and ends with an
/// ellipsis inside the limit.
fn fit(text: &str, limit: usize, escape: fn(char, &mut String)) -> String {
    let text = text.trim();
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        escape(character, &mut escaped);
    }
    if escaped.chars().count() <= limit {
        return escaped;
    }

    // One character stays free for the ellipsis.
    let budget = limit.saturating_sub(1);
    let mut fitted = String::with_capacity(budget);
    let mut length = 0;
    let mut piece = String::new();
    for character in text.chars() {
        piece.clear();
        escape(character, &mut piece);
        let piece_length = piece.chars().count();
        if length + piece_length > budget {
            break;
        }
        fitted.push_str(&piece);
        length += piece_length;
    }
    fitted.push(ELLIPSIS);
    fitted
}

#[cfg(test)]
mod tests {
    use super::{
        BODY_LIMIT, ChatMessage, FIELD_VALUE_LIMIT, LINK_LIMIT, MAX_FIELDS, TITLE_LIMIT, Tone,
        escape_discord, escape_slack, fit,
    };

    #[test]
    fn discord_receives_one_embed_and_no_mentions() {
        let rendered = ChatMessage::new("Server started")
            .body("Survival is up.")
            .field("Players", "3")
            .link("https://example.com/servers/42")
            .tone(Tone::Success)
            .to_discord();

        assert!(rendered.get("content").is_none(), "{rendered}");
        assert_eq!(rendered["allowed_mentions"]["parse"], serde_json::json!([]));
        let embed = &rendered["embeds"][0];
        assert_eq!(embed["title"], "Server started");
        assert_eq!(embed["description"], "Survival is up.");
        assert_eq!(embed["url"], "https://example.com/servers/42");
        assert_eq!(embed["color"], Tone::Success.discord_color());
        assert_eq!(embed["fields"][0]["name"], "Players");
        assert_eq!(embed["fields"][0]["value"], "3");
    }

    #[test]
    fn discord_text_cannot_mention_link_or_format() {
        let hostile = "@everyone <@123> [free](https://evil.example) **bold** https://evil.example";
        let rendered = ChatMessage::new(hostile)
            .body(hostile)
            .field(hostile, hostile)
            .to_discord();

        let embed = &rendered["embeds"][0];
        for text in [
            embed["title"].as_str(),
            embed["description"].as_str(),
            embed["fields"][0]["name"].as_str(),
            embed["fields"][0]["value"].as_str(),
        ] {
            // Each piece of syntax arrives escaped, which Discord shows as the
            // characters themselves and never acts on.
            let text = text.expect("every piece is rendered");
            assert!(text.contains(r"\<@123\>"), "a mention survived: {text}");
            assert!(
                text.contains(r"\[free\]\(https\://"),
                "a masked link survived: {text}"
            );
            assert!(text.contains(r"\*\*bold\*\*"), "emphasis survived: {text}");
            assert!(!text.contains("https://"), "an autolink survived: {text}");
        }
        assert_eq!(rendered["allowed_mentions"]["parse"], serde_json::json!([]));
    }

    #[test]
    fn slack_receives_verbatim_block_kit_with_a_fallback_text() {
        let rendered = ChatMessage::new("Player joined")
            .body("Steve joined Survival.")
            .field("Players", "4")
            .link("https://example.com/servers/42")
            .to_slack();

        assert_eq!(rendered["text"], "Player joined");
        let blocks = rendered["blocks"].as_array().expect("blocks are a list");
        assert_eq!(blocks.len(), 3, "{rendered}");
        assert_eq!(
            blocks[0]["text"]["text"],
            "*<https://example.com/servers/42|Player joined>*"
        );
        assert_eq!(blocks[1]["text"]["text"], "Steve joined Survival.");
        assert_eq!(blocks[2]["fields"][0]["text"], "*Players*\n4");
        for block in blocks {
            let texts = block["fields"]
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![block["text"].clone()]);
            for text in texts {
                assert_eq!(text["type"], "mrkdwn");
                assert_eq!(text["verbatim"], true, "{text}");
            }
        }
    }

    #[test]
    fn slack_text_cannot_mention_or_link() {
        let hostile = "<!channel> <@U123> <https://evil.example|click> & more";
        let rendered = ChatMessage::new(hostile).body(hostile).to_slack();

        let fallback = rendered["text"].as_str().expect("the fallback is text");
        let body = rendered["blocks"][1]["text"]["text"]
            .as_str()
            .expect("the body is text");
        for text in [fallback, body] {
            assert!(!text.contains('<'), "a control character survived: {text}");
            assert!(!text.contains('>'), "a control character survived: {text}");
            assert!(text.contains("&lt;!channel&gt;"), "{text}");
            assert!(text.contains("&amp; more"), "{text}");
        }
    }

    #[test]
    fn a_link_that_is_not_http_is_left_out() {
        for link in ["javascript:alert(1)", "not a url", "ftp://example.com/file"] {
            let rendered = ChatMessage::new("Hello").link(link).to_discord();
            assert!(
                rendered["embeds"][0].get("url").is_none(),
                "{link}: {rendered}"
            );
        }
    }

    #[test]
    fn a_slack_link_cannot_end_itself_early() {
        let rendered = ChatMessage::new("Open")
            .link("https://example.com/a|b?c=<d>")
            .to_slack();
        let heading = rendered["blocks"][0]["text"]["text"]
            .as_str()
            .expect("the heading is text");

        assert_eq!(heading.matches('|').count(), 1, "{heading}");
        assert_eq!(heading.matches('<').count(), 1, "{heading}");
        assert_eq!(heading.matches('>').count(), 1, "{heading}");
    }

    #[test]
    fn fields_past_the_limit_are_dropped() {
        let mut message = ChatMessage::new("Many");
        for index in 0..MAX_FIELDS + 3 {
            message = message.field(format!("Field {index}"), "value");
        }

        let rendered = message.to_discord();
        assert_eq!(
            rendered["embeds"][0]["fields"].as_array().map(Vec::len),
            Some(MAX_FIELDS)
        );
        let rendered = message.to_slack();
        assert_eq!(
            rendered["blocks"][1]["fields"].as_array().map(Vec::len),
            Some(MAX_FIELDS)
        );
    }

    #[test]
    fn long_text_is_cut_inside_the_limit_after_escaping() {
        // Every character escapes to two, so a naive cut before escaping would
        // send twice the limit and Discord would refuse the whole message.
        let underscores = "_".repeat(TITLE_LIMIT * 2);
        let title = fit(&underscores, TITLE_LIMIT, escape_discord);
        assert!(
            title.chars().count() <= TITLE_LIMIT,
            "{}",
            title.chars().count()
        );
        assert!(title.ends_with('…'));
        assert!(
            !title.ends_with("\\…"),
            "a cut left a dangling escape: {title}"
        );

        let ampersands = "&".repeat(BODY_LIMIT);
        let body = fit(&ampersands, BODY_LIMIT, escape_slack);
        assert!(body.chars().count() <= BODY_LIMIT);
        assert!(
            body.trim_end_matches('…').ends_with("&amp;"),
            "a cut entity: {body}"
        );

        let short = fit("fits", FIELD_VALUE_LIMIT, escape_slack);
        assert_eq!(short, "fits", "text inside the limit is never cut");
    }

    #[test]
    fn a_whole_discord_message_stays_inside_discords_total() {
        let long = "x".repeat(10_000);
        let mut message = ChatMessage::new(&long).body(&long);
        for _ in 0..MAX_FIELDS {
            message = message.field(&long, &long);
        }

        let rendered = message.to_discord();
        let embed = &rendered["embeds"][0];
        let mut total = embed["title"]
            .as_str()
            .map_or(0, |text| text.chars().count());
        total += embed["description"]
            .as_str()
            .map_or(0, |text| text.chars().count());
        for field in embed["fields"].as_array().into_iter().flatten() {
            total += field["name"]
                .as_str()
                .map_or(0, |text| text.chars().count());
            total += field["value"]
                .as_str()
                .map_or(0, |text| text.chars().count());
        }
        assert!(total <= 6_000, "Discord refuses more than 6,000: {total}");
    }

    #[test]
    fn a_blank_field_never_reaches_discord() {
        // Discord refuses a whole message over one empty field, which an empty
        // optional text in a payload would otherwise produce on every event.
        let rendered = ChatMessage::new("Updated")
            .field("description", "")
            .field("notes", "   ")
            .field("", "orphan")
            .field("name", "Survival")
            .to_discord();

        let fields = rendered["embeds"][0]["fields"]
            .as_array()
            .expect("the remaining field is rendered");
        assert_eq!(fields.len(), 1, "{rendered}");
        assert_eq!(fields[0]["name"], "name");
    }

    #[test]
    fn a_blank_title_still_reads_as_something() {
        let rendered = ChatMessage::new("  ").to_discord();
        assert_eq!(rendered["embeds"][0]["title"], "Notification");
    }

    #[test]
    fn a_link_too_long_for_a_slack_section_is_left_out() {
        let long = format!("https://example.com/{}", "a".repeat(LINK_LIMIT));
        let rendered = ChatMessage::new("t".repeat(TITLE_LIMIT))
            .link(&long)
            .to_slack();
        let heading = rendered["blocks"][0]["text"]["text"]
            .as_str()
            .expect("the heading is text");
        assert!(!heading.contains("example.com"), "{heading}");

        let fits = format!("https://example.com/{}", "a".repeat(LINK_LIMIT - 40));
        let rendered = ChatMessage::new("<&>".repeat(TITLE_LIMIT))
            .link(&fits)
            .to_slack();
        let heading = rendered["blocks"][0]["text"]["text"]
            .as_str()
            .expect("the heading is text");
        assert!(
            heading.contains("example.com"),
            "a link inside the limit is kept"
        );
        assert!(
            heading.chars().count() <= 3_000,
            "{}",
            heading.chars().count()
        );
    }

    #[test]
    fn a_blank_body_is_no_body() {
        let message = ChatMessage::new("Title").body("   ");
        assert!(
            message.to_discord()["embeds"][0]
                .get("description")
                .is_none()
        );
        assert_eq!(
            message.to_slack()["blocks"].as_array().map(Vec::len),
            Some(1)
        );
    }
}
