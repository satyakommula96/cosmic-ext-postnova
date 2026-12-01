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
    pub subject: String,
    pub body: String,
    /// Message-ID being replied to, without angle brackets.
    pub in_reply_to: Option<String>,
    /// Conversation chain, oldest first, without angle brackets.
    pub references: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    Sender,
    All,
}

/// A reply to `original`, quoting `text`. `me` is the replying account's
/// address, left out of Reply All recipients.
pub fn reply(original: &MessageSummary, text: &str, me: &str, kind: ReplyKind) -> Draft {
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
    Draft {
        to,
        cc,
        subject: prefixed("Re:", &original.subject),
        body: format!(
            "\n\nOn {when}, {} wrote:\n{quoted}",
            original.from.display()
        ),
        in_reply_to: original.message_id.clone(),
        references,
    }
}

/// A forward of `original` with its text inline.
pub fn forward(original: &MessageSummary, text: &str) -> Draft {
    let list = |a: &[Address]| a.iter().map(format_address).collect::<Vec<_>>().join(", ");
    let when = original
        .date
        .with_timezone(&Local)
        .format("%a, %b %-d, %Y at %H:%M");
    let mut header = format!(
        "\n\n---------- Forwarded message ----------\nFrom: {}\nDate: {when}\nSubject: {}\n",
        format_address(&original.from),
        original.subject
    );
    if !original.to.is_empty() {
        header.push_str(&format!("To: {}\n", list(&original.to)));
    }
    if !original.cc.is_empty() {
        header.push_str(&format!("Cc: {}\n", list(&original.cc)));
    }
    Draft {
        subject: prefixed("Fwd:", &original.subject),
        body: format!("{header}\n{text}"),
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
            "me@example.com",
            ReplyKind::Sender,
        );
        assert_eq!(d.to, vec![original().from]);
        assert!(d.cc.is_empty());
        assert_eq!(d.subject, "Re: Plans");
        assert!(d.body.contains("Ada wrote:\n> Hello\n>\n> Bye\n"));
        assert_eq!(d.in_reply_to.as_deref(), Some("m2@example.org"));
        assert_eq!(d.references, ["m1@example.org", "m2@example.org"]);
    }

    #[test]
    fn reply_all_skips_me_and_duplicates() {
        let d = reply(&original(), "", "ME@example.com", ReplyKind::All);
        let cc: Vec<_> = d.cc.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(cc, ["bob@example.org"]);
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
        let d = forward(&original(), "Body");
        assert_eq!(d.subject, "Fwd: Plans");
        assert!(d.body.contains("From: Ada <ada@example.org>"));
        assert!(d.body.ends_with("\nBody"));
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
