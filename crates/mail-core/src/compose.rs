// SPDX-License-Identifier: GPL-3.0-only

//! Drafting replies and forwards, and reading address fields.

use std::str::FromStr;

use chrono::Local;
use lettre::message::Mailboxes;

use crate::models::{Address, MessageSummary};

/// A message being written, before it becomes an [`crate::models::Outgoing`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub body: String,
    /// Message-ID being replied to, without angle brackets.
    pub in_reply_to: Option<String>,
    /// Conversation chain, oldest first, without angle brackets.
    pub references: Vec<String>,
    /// The replied-to or forwarded message, added below the new text.
    pub quote: Option<Quote>,
}

/// The original message under a reply or forward.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Quote {
    /// For the plain-text part: attribution and `> ` quoted lines (reply)
    /// or the forwarded header and text.
    pub text: String,
    /// For the HTML part: the original's own HTML, styles included, under
    /// an attribution, so it keeps its formatting. `None` for plain mail.
    pub html: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    Sender,
    All,
}

/// A reply to `original`, quoting `text` (and `html`, when the original has
/// it). `me` is the replying account's address, left out of Reply All
/// recipients.
pub fn reply(
    original: &MessageSummary,
    text: &str,
    html: Option<&str>,
    me: &str,
    kind: ReplyKind,
) -> Draft {
    let to = vec![original.from.clone()];
    let cc = match kind {
        ReplyKind::Sender => vec![],
        ReplyKind::All => {
            let mut seen: Vec<String> = vec![me.to_lowercase(), original.from.email.to_lowercase()];
            original
                .to
                .iter()
                .chain(&original.cc)
                .filter(|a| {
                    let email = a.email.to_lowercase();
                    let fresh = !email.is_empty() && !seen.contains(&email);
                    seen.push(email);
                    fresh
                })
                .cloned()
                .collect()
        }
    };
    let mut references: Vec<String> = original.thread_key.iter().cloned().collect();
    if let Some(id) = &original.message_id
        && !references.iter().any(|r| r.eq_ignore_ascii_case(id))
    {
        references.push(id.clone());
    }
    let when = original
        .date
        .with_timezone(&Local)
        .format("%a, %b %-d, %Y at %H:%M");
    let quoted: String = text
        .lines()
        .map(|l| {
            if l.is_empty() {
                ">\n".to_owned()
            } else {
                format!("> {l}\n")
            }
        })
        .collect();
    let attribution = format!("On {when}, {} wrote:", original.from.display());
    let html = html.map(|h| {
        format!(
            "<div class=\"postnova-quote\"><p>{}</p>\
             <blockquote type=\"cite\" style=\"margin:0 0 0 0.8ex;border-left:2px solid #cccccc;padding-left:1ex\">{}</blockquote></div>",
            escape_html(&attribution),
            embeddable_html(h)
        )
    });
    Draft {
        to,
        cc,
        bcc: vec![],
        subject: prefixed("Re:", &original.subject),
        body: String::new(),
        in_reply_to: original.message_id.clone(),
        references,
        quote: Some(Quote {
            text: format!("{attribution}\n{quoted}"),
            html,
        }),
    }
}

/// A forward of `original` with its text inline.
pub fn forward(original: &MessageSummary, text: &str, html: Option<&str>) -> Draft {
    let list = |a: &[Address]| a.iter().map(format_address).collect::<Vec<_>>().join(", ");
    let when = original
        .date
        .with_timezone(&Local)
        .format("%a, %b %-d, %Y at %H:%M");
    let mut lines = vec![
        ("From", format_address(&original.from)),
        ("Date", when.to_string()),
        ("Subject", original.subject.clone()),
    ];
    if !original.to.is_empty() {
        lines.push(("To", list(&original.to)));
    }
    if !original.cc.is_empty() {
        lines.push(("Cc", list(&original.cc)));
    }
    const MARK: &str = "---------- Forwarded message ----------";
    let mut header = format!("{MARK}\n");
    for (k, v) in &lines {
        header.push_str(&format!("{k}: {v}\n"));
    }
    let html = html.map(|h| {
        let rows: String = lines
            .iter()
            .map(|(k, v)| format!("{k}: {}<br>", escape_html(v)))
            .collect();
        format!(
            "<div class=\"postnova-quote\"><p>{MARK}<br>{rows}</p>{}</div>",
            embeddable_html(h)
        )
    });
    Draft {
        subject: prefixed("Fwd:", &original.subject),
        quote: Some(Quote {
            text: format!("{header}\n{text}"),
            html,
        }),
        ..Default::default()
    }
}

/// `Re: subject`, without stacking prefixes.
fn prefixed(prefix: &str, subject: &str) -> String {
    let trimmed = subject.trim();
    let lower = trimmed.to_lowercase();
    let already = [
        prefix.to_lowercase(),
        "re:".into(),
        "fw:".into(),
        "fwd:".into(),
        "aw:".into(),
        "sv:".into(),
    ]
    .iter()
    .any(|p| lower.starts_with(p.as_str()) && p.starts_with(&prefix.to_lowercase()[..2]));
    if already {
        trimmed.to_owned()
    } else {
        format!("{prefix} {trimmed}")
    }
}

/// `Name <email>`, or just the address.
pub fn format_address(a: &Address) -> String {
    match a.name.as_deref().filter(|n| !n.is_empty()) {
        Some(name) if name.contains([',', '"', '<', '>', '@']) => {
            format!("\"{}\" <{}>", name.replace('"', ""), a.email)
        }
        Some(name) => format!("{name} <{}>", a.email),
        None => a.email.clone(),
    }
}

/// Addresses for an editable field.
pub fn format_addresses(list: &[Address]) -> String {
    list.iter()
        .map(format_address)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The signature block: the conventional "-- " separator line, then the
/// signature.
pub fn signature_block(signature: &str) -> String {
    format!("-- \n{}", signature.trim_end())
}

/// Puts the signature into a message body: before quoted text (a reply's
/// "On … wrote:" or a forward's header), else at the end. `previous` is
/// replaced when switching accounts.
pub fn place_signature(body: &str, previous: &str, signature: &str) -> String {
    let mut body = body.to_owned();
    if !previous.trim().is_empty() {
        let old = format!("\n\n{}", signature_block(previous));
        if let Some(at) = body.find(&old) {
            body.replace_range(at..at + old.len(), "");
        }
    }
    if signature.trim().is_empty() {
        return body;
    }
    let block = format!("\n\n{}", signature_block(signature));
    let quote_at = ["\n\nOn ", "\n\n---------- Forwarded message"]
        .iter()
        .filter_map(|m| body.find(m))
        .min();
    match quote_at {
        Some(at) => {
            body.insert_str(at, &block);
            body
        }
        None => format!("{}{block}", body.trim_end_matches('\n')),
    }
}

/// The parts of a message: plain text, and HTML when the new text is
/// formatted or the quoted original is HTML.
pub fn assemble(body: &str, quote: Option<&Quote>) -> (String, Option<String>) {
    let mut text = body.trim_end().to_owned();
    if let Some(q) = quote {
        text.push_str("\n\n");
        text.push_str(&q.text);
    }
    let quote_html = quote.and_then(|q| q.html.as_deref());
    let html = if has_formatting(body) || quote_html.is_some() {
        let mine = if has_formatting(body) {
            markdown_to_html(body)
        } else {
            plain_to_html(body)
        };
        Some(match quote_html {
            Some(q) => format!("{mine}<br>{q}"),
            None => mine,
        })
    } else {
        None
    };
    (text, html)
}

/// Splits a saved draft back into the new text and the quote that
/// [`assemble`] added, so reopening it keeps the quote's formatting.
pub fn split_saved(text: &str, html: Option<&str>) -> (String, Option<Quote>) {
    const QUOTE_DIV: &str = "<div class=\"postnova-quote\">";
    // Where the quote starts in the text: a forward header, or the last
    // "On …, … wrote:" line.
    let forward_at = text.find(&format!(
        "\n\n{}",
        "---------- Forwarded message ----------"
    ));
    let reply_at = text
        .match_indices("\n\nOn ")
        .map(|(i, _)| i)
        .filter(|&i| {
            text[i + 2..]
                .lines()
                .next()
                .is_some_and(|l| l.trim_end().ends_with("wrote:"))
        })
        .last();
    let Some(at) = forward_at.or(reply_at) else {
        return (text.to_owned(), None);
    };
    let quote_html = html.and_then(|h| {
        // Drafts saved before the rename mark the quote with the old class.
        let start = h
            .find(QUOTE_DIV)
            .or_else(|| h.find("<div class=\"cosmic-mail-quote\">"))?;
        let mut q = &h[start..];
        for tail in ["</html>", "</body>"] {
            if let Some(end) = q.to_ascii_lowercase().rfind(tail) {
                q = &q[..end];
            }
        }
        Some(q.trim_end().to_owned())
    });
    (
        text[..at].to_owned(),
        Some(Quote {
            text: text[at + 2..].to_owned(),
            html: quote_html,
        }),
    )
}

/// Plain text as simple HTML: escaped, line breaks kept.
fn plain_to_html(text: &str) -> String {
    let body = escape_html(text.trim_end()).replace('\n', "<br>\n");
    format!("<div style=\"white-space:pre-wrap\">{body}</div>")
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// An email's HTML ready to nest inside another message: its `<style>`
/// blocks (from the head) followed by the content of its `<body>`.
fn embeddable_html(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut styles = String::new();
    let mut from = 0;
    while let Some(start) = lower[from..].find("<style").map(|i| i + from) {
        let Some(end) = lower[start..].find("</style>").map(|i| i + start + 8) else {
            break;
        };
        // Only head styles: body styles come along with the body.
        let body_start = lower.find("<body").unwrap_or(usize::MAX);
        if start < body_start {
            styles.push_str(&html[start..end]);
        }
        from = end;
    }
    let body = match lower.find("<body") {
        Some(open) => {
            let content_start = lower[open..].find('>').map_or(open, |i| open + i + 1);
            let content_end = lower.rfind("</body>").filter(|&e| e >= content_start);
            &html[content_start..content_end.unwrap_or(html.len())]
        }
        None => html,
    };
    format!("{styles}{body}")
}

/// Whether text uses any Markdown formatting worth sending as HTML.
pub fn has_formatting(text: &str) -> bool {
    let inline = ["**", "__", "~~", "`", "](", "<u>"];
    let line_starts = ["# ", "## ", "### ", "- ", "* ", "> ", "1. "];
    inline.iter().any(|m| text.contains(m))
        || text.lines().any(|l| {
            let l = l.trim_start();
            line_starts.iter().any(|p| l.starts_with(p))
                || (l.starts_with('*') && l.ends_with('*') && l.len() > 2)
        })
}

/// Renders the composer's Markdown to an HTML email. Raw HTML typed in the
/// text is shown as text, except `<u>`/`</u>` for underline.
pub fn markdown_to_html(text: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, html};
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES;
    let events = Parser::new_ext(text, options).map(|event| match event {
        Event::Html(raw) | Event::InlineHtml(raw) => {
            let tag = raw.trim().to_ascii_lowercase();
            if tag == "<u>" || tag == "</u>" {
                Event::InlineHtml(tag.into())
            } else {
                Event::Text(raw)
            }
        }
        // Single line breaks are kept, as people expect in email.
        Event::SoftBreak => Event::HardBreak,
        other => other,
    });
    let mut body = String::new();
    html::push_html(&mut body, events);
    format!(
        "<!doctype html><html><body style=\"font-family:sans-serif;font-size:14px;line-height:1.5\">{body}</body></html>"
    )
}

/// A new message from a `mailto:` link (RFC 6068): recipients from the
/// path and the `to`, `cc` and `bcc` fields, plus `subject` and `body`.
/// Addresses that do not parse are left out. `None` when `url` is not a
/// `mailto:` link.
pub fn from_mailto(url: &str) -> Option<Draft> {
    let url = url.trim();
    let rest = url
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
        .map(|_| &url[7..])?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let addresses = |raw: &str| {
        percent_decode(raw)
            .split(',')
            .filter_map(|a| parse_addresses(a).ok())
            .flatten()
            .collect::<Vec<_>>()
    };
    let mut draft = Draft {
        to: addresses(path),
        ..Default::default()
    };
    for field in query.split('&') {
        let (name, value) = field.split_once('=').unwrap_or((field, ""));
        match name.to_ascii_lowercase().as_str() {
            "to" => draft.to.extend(addresses(value)),
            "cc" => draft.cc.extend(addresses(value)),
            "bcc" => draft.bcc.extend(addresses(value)),
            "subject" => draft.subject = percent_decode(value),
            // Line breaks are encoded as %0D%0A.
            "body" => draft.body = percent_decode(value).replace("\r\n", "\n"),
            _ => {}
        }
    }
    Some(draft)
}

/// Decodes `%XX` escapes (UTF-8). Unlike form encoding, `+` stays `+`, as
/// `mailto:` links use it in addresses.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| char::from(b).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Reads a comma-separated address field like `Ada <ada@x.org>, bob@y.org`.
pub fn parse_addresses(input: &str) -> Result<Vec<Address>, String> {
    let input = input.trim().trim_end_matches([',', ';']);
    if input.is_empty() {
        return Ok(vec![]);
    }
    let normalized = input.replace(';', ",");
    let mailboxes = Mailboxes::from_str(&normalized).map_err(|_| input.to_owned())?;
    Ok(mailboxes
        .into_iter()
        .map(|m| Address {
            name: m.name,
            email: m.email.to_string(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailto_links_fill_a_new_message() {
        let d = from_mailto(
            "MAILTO:ada@x.org,bob+lists@y.org?cc=c%40z.org&Subject=Hi%20there%21&body=Line%201%0D%0ALine%202&bcc=d@z.org&x-other=1",
        )
        .unwrap();
        let emails = |list: &[Address]| list.iter().map(|a| a.email.clone()).collect::<Vec<_>>();
        assert_eq!(emails(&d.to), ["ada@x.org", "bob+lists@y.org"]);
        assert_eq!(emails(&d.cc), ["c@z.org"]);
        assert_eq!(emails(&d.bcc), ["d@z.org"]);
        assert_eq!(d.subject, "Hi there!");
        assert_eq!(d.body, "Line 1\nLine 2");
        assert!(from_mailto("https://x.org").is_none());
        // No recipient, and a broken escape kept as typed.
        let d = from_mailto("mailto:?subject=100%").unwrap();
        assert!(d.to.is_empty());
        assert_eq!(d.subject, "100%");
    }
    use chrono::Utc;

    fn original() -> MessageSummary {
        MessageSummary {
            id: 1,
            account_id: 1,
            folder_id: 1,
            uid: 1,
            from: Address {
                name: Some("Ada".into()),
                email: "ada@example.org".into(),
            },
            to: vec![
                Address {
                    name: None,
                    email: "me@example.com".into(),
                },
                Address {
                    name: Some("Bob".into()),
                    email: "bob@example.org".into(),
                },
            ],
            cc: vec![Address {
                name: None,
                email: "Ada@example.org".into(),
            }],
            subject: "Plans".into(),
            preview: String::new(),
            date: Utc::now(),
            unread: false,
            flagged: false,
            message_id: Some("m2@example.org".into()),
            thread_key: Some("m1@example.org".into()),
            answered: false,
            has_attachments: false,
            labels: vec![],
            thread_count: 2,
        }
    }

    #[test]
    fn reply_sender_quotes_and_threads() {
        let d = reply(
            &original(),
            "Hello\n\nBye",
            None,
            "me@example.com",
            ReplyKind::Sender,
        );
        assert_eq!(d.to, vec![original().from]);
        assert!(d.cc.is_empty());
        assert_eq!(d.subject, "Re: Plans");
        let quote = d.quote.as_ref().unwrap();
        assert!(quote.text.contains("Ada wrote:\n> Hello\n>\n> Bye\n"));
        assert!(d.body.is_empty() && quote.html.is_none());
        assert_eq!(d.in_reply_to.as_deref(), Some("m2@example.org"));
        assert_eq!(d.references, ["m1@example.org", "m2@example.org"]);
    }

    #[test]
    fn reply_all_skips_me_and_duplicates() {
        let d = reply(&original(), "", None, "ME@example.com", ReplyKind::All);
        let cc: Vec<_> = d.cc.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(cc, ["bob@example.org"]);
    }

    #[test]
    fn html_replies_keep_the_original_styles() {
        let original_html = "<html><head><style>.x{color:red}</style></head>\
                             <body class=\"b\"><p class=\"x\">Hi &amp; bye</p></body></html>";
        let d = reply(
            &original(),
            "Hi & bye",
            Some(original_html),
            "me@example.com",
            ReplyKind::Sender,
        );
        let quote = d.quote.as_ref().unwrap();
        let html = quote.html.as_deref().unwrap();
        assert!(html.contains("<style>.x{color:red}</style><p class=\"x\">Hi &amp; bye</p>"));
        assert!(html.contains("<blockquote type=\"cite\""));
        assert!(!html.contains("<body") && !html.contains("<head"));

        let (text, html) = assemble("Thanks <3\nSee you", d.quote.as_ref());
        assert!(text.starts_with("Thanks <3\nSee you\n\nOn "));
        assert!(text.contains("> Hi & bye"));
        let html = html.unwrap();
        assert!(
            html.starts_with("<div style=\"white-space:pre-wrap\">Thanks &lt;3<br>\nSee you</div>")
        );
        assert!(html.contains("color:red"));
    }

    #[test]
    fn saved_drafts_split_back_into_text_and_quote() {
        let d = reply(
            &original(),
            "Hi",
            Some("<p>Hi</p>"),
            "me@example.com",
            ReplyKind::Sender,
        );
        let (text, html) = assemble("Sounds good\n\n-- \nSatya", d.quote.as_ref());
        let (body, quote) = split_saved(&text, html.as_deref());
        assert_eq!(body, "Sounds good\n\n-- \nSatya");
        assert_eq!(quote, d.quote);
        // No quote: unchanged.
        assert_eq!(
            split_saved("Just text", None),
            ("Just text".to_owned(), None)
        );
    }

    #[test]
    fn plain_replies_stay_plain() {
        let d = reply(
            &original(),
            "Hello",
            None,
            "me@example.com",
            ReplyKind::Sender,
        );
        let (text, html) = assemble("Sure", d.quote.as_ref());
        assert!(text.starts_with("Sure\n\nOn "));
        assert!(html.is_none());
        assert_eq!(
            assemble("**Sure**", None)
                .1
                .as_deref()
                .map(|h| h.contains("<strong>")),
            Some(true)
        );
    }

    #[test]
    fn subjects_do_not_stack() {
        assert_eq!(prefixed("Re:", "RE: Plans"), "RE: Plans");
        assert_eq!(prefixed("Fwd:", "Re: Plans"), "Fwd: Re: Plans");
        assert_eq!(prefixed("Fwd:", "Fwd: Plans"), "Fwd: Plans");
        assert_eq!(prefixed("Re:", ""), "Re: ");
    }

    #[test]
    fn forward_includes_headers() {
        let d = forward(&original(), "Body", None);
        assert_eq!(d.subject, "Fwd: Plans");
        let quote = d.quote.unwrap();
        assert!(quote.text.contains("From: Ada <ada@example.org>"));
        assert!(quote.text.ends_with("\nBody"));
        assert!(d.to.is_empty() && d.in_reply_to.is_none());
    }

    #[test]
    fn signatures_go_above_quotes_and_swap() {
        let reply = "\n\nOn Tue, Ada wrote:\n> hi\n";
        let signed = place_signature(reply, "", "Satya");
        assert_eq!(signed, "\n\n-- \nSatya\n\nOn Tue, Ada wrote:\n> hi\n");
        let swapped = place_signature(&signed, "Satya", "S. K.\nExampleCo");
        assert_eq!(
            swapped,
            "\n\n-- \nS. K.\nExampleCo\n\nOn Tue, Ada wrote:\n> hi\n"
        );
        assert_eq!(place_signature("", "", "Satya"), "\n\n-- \nSatya");
        assert_eq!(place_signature("\n\n-- \nSatya", "Satya", ""), "");
    }

    #[test]
    fn markdown_becomes_safe_html() {
        let html = markdown_to_html(
            "**bold** *it* <u>under</u> ~~gone~~\n- one\n- two\n\n<script>x</script>",
        );
        assert!(html.contains("<strong>bold</strong>") && html.contains("<em>it</em>"));
        assert!(html.contains("<u>under</u>") && html.contains("<del>gone</del>"));
        assert!(html.contains("<li>one</li>"));
        assert!(!html.contains("<script>"), "raw HTML is escaped");
        assert!(
            has_formatting("**x**") && has_formatting("- item") && !has_formatting("Just a note.")
        );
    }

    #[test]
    fn parses_address_fields() {
        let list = parse_addresses("Ada Lovelace <ada@x.org>, bob@y.org; ").unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(list[1].email, "bob@y.org");
        assert!(parse_addresses("not an address").is_err());
        assert!(parse_addresses("  ").unwrap().is_empty());
        let round = format_addresses(&list);
        assert_eq!(parse_addresses(&round).unwrap(), list);
    }
}
