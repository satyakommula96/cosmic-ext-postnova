// SPDX-License-Identifier: GPL-3.0-only

//! Turning raw RFC 5322 bytes into model types.

use chrono::{DateTime, TimeZone, Utc};
use mail_parser::{MessageParser, MimeHeaders};

use crate::db::NewMessage;
use crate::models::{Address, Attachment, MessageBody, MessageId};

const PREVIEW_CHARS: usize = 160;

/// Builds cache headers from a raw header block (or full message).
pub fn headers(
    uid: u32,
    raw: &[u8],
    fallback_date: Option<DateTime<Utc>>,
    unread: bool,
    flagged: bool,
) -> NewMessage {
    let parsed = MessageParser::default().parse_headers(raw);
    let addresses = |a: Option<&mail_parser::Address<'_>>| -> Vec<Address> {
        a.map(|a| a.iter().filter_map(to_address).collect())
            .unwrap_or_default()
    };
    // Every Message-ID this message points at: its References and the one
    // it replies to, normalized.
    let references: Vec<String> = parsed
        .as_ref()
        .map(|m| {
            let mut ids: Vec<String> = Vec::new();
            for value in [m.references(), m.in_reply_to()] {
                let list: Vec<String> = match (value.as_text_list(), value.as_text()) {
                    (Some(l), _) => l.iter().map(|s| s.to_string()).collect(),
                    (None, Some(t)) => vec![t.to_owned()],
                    _ => vec![],
                };
                for id in list {
                    let id = normalize_id(&id);
                    if !id.is_empty() && !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
            ids
        })
        .unwrap_or_default();
    let thread_key = parsed.as_ref().and_then(|m| {
        let first = |v: &mail_parser::HeaderValue<'_>| -> Option<String> {
            v.as_text_list()
                .and_then(|l| l.first().map(|s| s.to_string()))
                .or_else(|| v.as_text().map(str::to_owned))
        };
        // The conversation's root: the first References entry, else the
        // message being replied to, else this message itself.
        first(m.references())
            .or_else(|| first(m.in_reply_to()))
            .or_else(|| m.message_id().map(str::to_owned))
            .map(|id| normalize_id(&id))
            .filter(|id| !id.is_empty())
    });
    let (subject, from, to, cc, date, message_id) = match &parsed {
        Some(m) => (
            m.subject().unwrap_or_default().to_owned(),
            addresses(m.from()).into_iter().next(),
            addresses(m.to()),
            addresses(m.cc()),
            m.date()
                .and_then(|d| Utc.timestamp_opt(d.to_timestamp(), 0).single()),
            m.message_id().map(str::to_owned),
        ),
        None => (String::new(), None, vec![], vec![], None, None),
    };
    // A multipart/mixed message nearly always carries attachments.
    let has_attachments = parsed.as_ref().is_some_and(|m| {
        m.content_type().is_some_and(|ct| {
            ct.ctype().eq_ignore_ascii_case("multipart")
                && ct
                    .subtype()
                    .is_some_and(|s| s.eq_ignore_ascii_case("mixed"))
        })
    });
    NewMessage {
        uid,
        message_id,
        thread_key,
        references,
        subject,
        from: from.unwrap_or(Address {
            name: None,
            email: String::new(),
        }),
        to,
        cc,
        date: date.or(fallback_date).unwrap_or_else(Utc::now),
        unread,
        flagged,
        answered: false,
        has_attachments,
        labels: Vec::new(),
    }
}

/// Parses a full message into its readable parts.
pub fn body(id: MessageId, raw: &[u8]) -> MessageBody {
    let Some(m) = MessageParser::default().parse(raw) else {
        return MessageBody {
            id,
            text: String::from_utf8_lossy(raw).into_owned(),
            html: None,
            attachments: vec![],
            inline_images: vec![],
            unsubscribe: None,
            invite: None,
            protection: None,
        };
    };
    let attachments = m
        .attachments()
        // Signatures and encryption envelopes are not files to show.
        .filter(|part| !is_crypto_part(part))
        .map(|part| Attachment {
            name: part.attachment_name().unwrap_or("attachment").to_owned(),
            mime_type: part
                .content_type()
                .map(|c| match c.subtype() {
                    Some(sub) => format!("{}/{sub}", c.ctype()),
                    None => c.ctype().to_owned(),
                })
                .unwrap_or_else(|| "application/octet-stream".into()),
            size: part.contents().len(),
        })
        .collect();
    // Images the HTML embeds by content id; capped so a hostile message
    // cannot balloon memory.
    let mut inline_bytes = 0usize;
    let inline_images: Vec<(String, String, Vec<u8>)> = m
        .parts
        .iter()
        .filter_map(|part| {
            let id = part.content_id()?.to_owned();
            let ctype = part.content_type()?;
            if !ctype.ctype().eq_ignore_ascii_case("image") {
                return None;
            }
            let mime = format!("image/{}", ctype.subtype().unwrap_or("png"));
            let data = part.contents().to_vec();
            inline_bytes += data.len();
            (data.len() <= 5 * 1024 * 1024 && inline_bytes <= 20 * 1024 * 1024)
                .then_some((id, mime, data))
        })
        .collect();
    MessageBody {
        id,
        text: m.body_text(0).map(|t| t.into_owned()).unwrap_or_default(),
        html: m
            .html_part(0)
            .is_some_and(|p| p.is_text_html())
            .then(|| m.body_html(0).map(|h| h.into_owned()))
            .flatten(),
        attachments,
        inline_images,
        unsubscribe: m.header_raw("List-Unsubscribe").and_then(|list| {
            crate::models::Unsubscribe::from_headers(list, m.header_raw("List-Unsubscribe-Post"))
        }),
        invite: invite(&m),
        protection: protection(&m),
    }
}

fn mime_of(part: &mail_parser::MessagePart<'_>) -> (String, String) {
    part.content_type()
        .map(|c| {
            (
                c.ctype().to_ascii_lowercase(),
                c.subtype().unwrap_or_default().to_ascii_lowercase(),
            )
        })
        .unwrap_or_default()
}

fn is_crypto_part(part: &mail_parser::MessagePart<'_>) -> bool {
    matches!(
        mime_of(part),
        (t, s) if t == "application" && matches!(
            s.as_str(),
            "pgp-signature" | "pgp-encrypted" | "pkcs7-signature" | "x-pkcs7-signature"
        )
    )
}

/// How the message is signed or encrypted, from its top-level type.
fn protection(m: &mail_parser::Message<'_>) -> Option<crate::crypto::Protection> {
    use crate::crypto::{Protection, Scheme};
    let top = m.parts.first()?;
    let ctype = top.content_type()?;
    let param = |name: &str| ctype.attribute(name).map(|v| v.to_ascii_lowercase());
    match mime_of(top) {
        (t, s) if t == "multipart" && s == "signed" => match param("protocol").as_deref() {
            Some("application/pgp-signature") => Some(Protection::Signed(Scheme::Pgp)),
            Some("application/pkcs7-signature" | "application/x-pkcs7-signature") => {
                Some(Protection::Signed(Scheme::Smime))
            }
            _ => None,
        },
        (t, s) if t == "multipart" && s == "encrypted" => (param("protocol").as_deref()
            == Some("application/pgp-encrypted"))
        .then_some(Protection::Encrypted(Scheme::Pgp)),
        (t, s) if t == "application" && matches!(s.as_str(), "pkcs7-mime" | "x-pkcs7-mime") => {
            match param("smime-type").as_deref() {
                Some("signed-data") => Some(Protection::Signed(Scheme::Smime)),
                _ => Some(Protection::Encrypted(Scheme::Smime)),
            }
        }
        _ => m
            .body_text(0)
            .is_some_and(|t| t.contains("-----BEGIN PGP MESSAGE-----"))
            .then_some(Protection::InlinePgp),
    }
}

/// The meeting in a `text/calendar` part (inline or attached `.ics`).
fn invite(m: &mail_parser::Message<'_>) -> Option<Box<crate::calendar::Invite>> {
    m.parts.iter().find_map(|part| {
        let ctype = part.content_type()?;
        let calendar = (ctype.ctype().eq_ignore_ascii_case("text")
            && ctype
                .subtype()
                .is_some_and(|s| s.eq_ignore_ascii_case("calendar")))
            || (ctype.ctype().eq_ignore_ascii_case("application")
                && ctype
                    .subtype()
                    .is_some_and(|s| s.eq_ignore_ascii_case("ics")));
        if !calendar {
            return None;
        }
        let text = String::from_utf8_lossy(part.contents());
        crate::calendar::Invite::parse(&text).map(Box::new)
    })
}

/// Message-IDs compare without angle brackets and case-insensitively.
pub fn normalize_id(id: &str) -> String {
    id.trim().trim_matches(['<', '>']).to_ascii_lowercase()
}

/// The `index`-th attachment of a raw message: (file name, MIME type, bytes).
pub fn attachment(raw: &[u8], index: usize) -> Option<(String, String, Vec<u8>)> {
    let m = MessageParser::default().parse(raw)?;
    let part = m.attachments().nth(index)?;
    let mime = part
        .content_type()
        .map(|c| match c.subtype() {
            Some(sub) => format!("{}/{sub}", c.ctype()),
            None => c.ctype().to_owned(),
        })
        .unwrap_or_else(|| "application/octet-stream".into());
    Some((
        safe_file_name(part.attachment_name().unwrap_or("attachment")),
        mime,
        part.contents().to_vec(),
    ))
}

/// A file name that cannot escape the folder it is saved in.
pub fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim().to_owned();
    if cleaned.is_empty() {
        "attachment".into()
    } else {
        cleaned.chars().take(200).collect()
    }
}

/// A one-line summary of a message's text, skipping quoted replies.
pub fn preview(text: &str) -> String {
    let mut out = String::new();
    for word in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('>'))
        .flat_map(str::split_whitespace)
    {
        if out.chars().count() >= PREVIEW_CHARS {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out.chars().take(PREVIEW_CHARS).collect()
}

fn to_address(a: &mail_parser::Addr<'_>) -> Option<Address> {
    Some(Address {
        name: a.name().map(str::to_owned),
        email: a.address()?.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &[u8] = b"From: Ada Lovelace <ada@example.org>\r\n\
To: me@example.com, Bob <bob@example.com>\r\n\
Subject: =?UTF-8?Q?Caf=C3=A9_notes?=\r\n\
Date: Tue, 1 Dec 2026 10:00:00 +0000\r\n\
Message-ID: <abc@example.org>\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Hello there,\r\n\
> quoted line\r\n\
see you soon.\r\n";

    #[test]
    fn parses_headers() {
        let m = headers(7, RAW, None, true, false);
        assert_eq!(m.uid, 7);
        assert_eq!(m.subject, "Café notes");
        assert_eq!(m.from.display(), "Ada Lovelace");
        assert_eq!(m.to.len(), 2);
        assert_eq!(m.message_id.as_deref(), Some("abc@example.org"));
        assert_eq!(m.date.to_rfc3339(), "2026-12-01T10:00:00+00:00");
    }

    #[test]
    fn mixed_messages_are_marked_as_having_attachments() {
        let mixed = b"Subject: files\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n";
        let plain = b"Subject: hi\r\nContent-Type: text/plain\r\n\r\n";
        assert!(headers(1, mixed, None, false, false).has_attachments);
        assert!(!headers(2, plain, None, false, false).has_attachments);
    }

    #[test]
    fn thread_key_is_conversation_root() {
        let reply = b"Message-ID: <c@x>\r\nIn-Reply-To: <b@x>\r\nReferences: <A@x> <b@x>\r\nSubject: Re: hi\r\n\r\n";
        assert_eq!(
            headers(1, reply, None, false, false).thread_key.as_deref(),
            Some("a@x")
        );
        let first = b"Message-ID: <A@x>\r\nSubject: hi\r\n\r\n";
        assert_eq!(
            headers(2, first, None, false, false).thread_key.as_deref(),
            Some("a@x")
        );
        let only_reply_to = b"Message-ID: <d@x>\r\nIn-Reply-To: <a@X>\r\n\r\n";
        assert_eq!(
            headers(3, only_reply_to, None, false, false)
                .thread_key
                .as_deref(),
            Some("a@x")
        );
    }

    #[test]
    fn parses_body_and_preview() {
        let b = body(1, RAW);
        assert!(b.text.contains("see you soon"));
        assert!(b.html.is_none());
        assert_eq!(preview(&b.text), "Hello there, see you soon.");
    }
}

/// A one-time sign-in or verification code in a message, e.g. `482913`.
/// Only looks when the text talks about a code, and skips years and long
/// numbers such as order or phone numbers.
pub fn verification_code(subject: &str, preview: &str) -> Option<String> {
    const HINTS: &[&str] = &[
        "code",
        "verification",
        "verify",
        "otp",
        "passcode",
        "one-time",
        "one time",
        "2fa",
        "two-factor",
        "sign-in",
        "login",
    ];
    let text = format!("{subject} {preview}");
    let lower = text.to_lowercase();
    if !HINTS.iter().any(|h| lower.contains(h)) {
        return None;
    }
    let looks_like_year = |s: &str| s.len() == 4 && (s.starts_with("19") || s.starts_with("20"));
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .map(|t| t.trim_matches('-'))
        .map(|t| t.replace('-', ""))
        .find(|t| {
            (4..=8).contains(&t.len())
                && t.chars().all(|c| c.is_ascii_digit())
                && !looks_like_year(t)
        })
}

#[cfg(test)]
mod file_name_tests {
    use super::safe_file_name;

    #[test]
    fn file_names_cannot_escape() {
        assert_eq!(safe_file_name("../../.bashrc"), "bashrc");
        assert_eq!(safe_file_name("C:\\Windows\\evil.exe"), "evil.exe");
        assert_eq!(safe_file_name("report: Q3?.pdf"), "report_ Q3_.pdf");
        assert_eq!(safe_file_name(".."), "attachment");
        assert_eq!(safe_file_name("photo.jpg"), "photo.jpg");
    }
}

#[cfg(test)]
mod code_tests {
    use super::verification_code;

    #[test]
    fn finds_codes_only_when_the_text_is_about_one() {
        assert_eq!(
            verification_code(
                "Please verify your device",
                "Verification code: 482913. A sign-in"
            ),
            Some("482913".into())
        );
        assert_eq!(
            verification_code("Your code is 123-456", ""),
            Some("123456".into())
        );
        assert_eq!(
            verification_code("Invoice 48291", "Payment received"),
            None,
            "no hint words"
        );
        assert_eq!(
            verification_code("Login alert", "New sign-in on 12 Dec 2026"),
            None,
            "years and days are not codes"
        );
        assert_eq!(
            verification_code("Your OTP", "call 0123456789 for help"),
            None,
            "too long"
        );
    }
}

/// The new part of a reply: drops quoted lines and everything from the
/// "On … wrote:" / "-----Original Message-----" / Outlook "From: … Sent:"
/// header of the quoted original onwards.
pub fn strip_quoted(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept: Vec<&str> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        let lower = t.to_lowercase();
        let next = lines
            .get(i + 1)
            .map(|l| l.trim().to_lowercase())
            .unwrap_or_default();
        let attribution = (lower.starts_with("on ")
            && (lower.ends_with("wrote:") || next.ends_with("wrote:")))
            || lower.ends_with(" wrote:") && lower.contains('@');
        let original = lower.starts_with("-----original message")
            || lower.starts_with("---------- forwarded message")
            || (lower.starts_with("from:")
                && lines.iter().skip(i + 1).take(4).any(|l| {
                    let l = l.trim().to_lowercase();
                    l.starts_with("sent:") || l.starts_with("date:")
                }));
        if attribution || original {
            break;
        }
        if t.starts_with('>') {
            continue;
        }
        kept.push(line.trim_end());
    }
    while kept.last().is_some_and(|l| l.is_empty()) {
        kept.pop();
    }
    while kept.first().is_some_and(|l| l.is_empty()) {
        kept.remove(0);
    }
    kept.join("\n")
}

#[cfg(test)]
mod quote_tests {
    use super::strip_quoted;

    #[test]
    fn keeps_only_the_new_text() {
        let reply = "Sounds good, see you then.\n\nOn Tue, Dec 1, 2026 at 10:00 AM Ada <ada@x.org> wrote:\n> Lunch at noon?\n";
        assert_eq!(strip_quoted(reply), "Sounds good, see you then.");
        let wrapped =
            "Yes.\n\nOn Tue, Dec 1, 2026 at 10:00 AM Ada Lovelace\n<ada@x.org> wrote:\n> Lunch?";
        assert_eq!(strip_quoted(wrapped), "Yes.");
        let outlook = "Approved.\n\nFrom: Bob <bob@y.org>\nSent: Monday\nTo: Me\nSubject: Budget\n\nPlease approve.";
        assert_eq!(strip_quoted(outlook), "Approved.");
        let inline = "> question one\nanswer one\n> question two\nanswer two";
        assert_eq!(strip_quoted(inline), "answer one\nanswer two");
        assert_eq!(strip_quoted("Just text"), "Just text");
    }
}
