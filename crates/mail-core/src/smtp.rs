// SPDX-License-Identifier: GPL-3.0-only

//! Building and sending messages over SMTP.

use lettre::message::{Mailbox, MultiPart, header::ContentType};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use crate::config::{AccountConfig, Security};
use crate::error::{Error, Result};
use crate::models::{Address, Outgoing};

/// Builds the RFC 5322 message for `out`, sent from `account`.
pub fn build(account: &AccountConfig, out: &Outgoing) -> Result<Message> {
    with_body(headers(account, out)?, out)
}

/// Plain text, or plain text plus HTML when the message is formatted, and
/// the attachments after it.
fn with_body(builder: lettre::message::MessageBuilder, out: &Outgoing) -> Result<Message> {
    use lettre::message::{Attachment, SinglePart};
    // An answer to an invitation: the text and its iCalendar form, which
    // calendar programs act on.
    if let Some(ics) = &out.calendar {
        let calendar = SinglePart::builder()
            .header(
                ContentType::parse("text/calendar; method=REPLY; charset=utf-8")
                    .expect("valid MIME type"),
            )
            .body(ics.clone());
        return builder
            .multipart(
                MultiPart::alternative()
                    .singlepart(SinglePart::plain(out.text.clone()))
                    .singlepart(calendar),
            )
            .map_err(|e| Error::Message(e.to_string()));
    }
    let built = if out.attachments.is_empty() {
        match &out.html {
            Some(html) => builder.multipart(MultiPart::alternative_plain_html(
                out.text.clone(),
                html.clone(),
            )),
            None => builder
                .header(ContentType::TEXT_PLAIN)
                .body(out.text.clone()),
        }
    } else {
        let mut mixed = match &out.html {
            Some(html) => MultiPart::mixed().multipart(MultiPart::alternative_plain_html(
                out.text.clone(),
                html.clone(),
            )),
            None => MultiPart::mixed().singlepart(SinglePart::plain(out.text.clone())),
        };
        for file in &out.attachments {
            let content_type = ContentType::parse(&file.mime_type).unwrap_or_else(|_| {
                ContentType::parse("application/octet-stream").expect("valid MIME type")
            });
            mixed = mixed.singlepart(
                Attachment::new(file.name.clone()).body(file.data.as_ref().clone(), content_type),
            );
        }
        builder.multipart(mixed)
    };
    built.map_err(|e| Error::Message(e.to_string()))
}

/// A draft: like [`build`], but recipients are optional and the
/// Message-ID is `draft_id`, so a later save can find and replace it.
pub fn build_draft(account: &AccountConfig, out: &Outgoing, draft_id: &str) -> Result<Message> {
    let me: lettre::Address = account
        .email
        .parse()
        .map_err(|e| Error::Message(format!("{}: {e}", account.email)))?;
    let envelope = lettre::address::Envelope::new(Some(me.clone()), vec![me])
        .map_err(|e| Error::Message(e.to_string()))?;
    let builder = headers(account, out)?
        .message_id(Some(format!(
            "<{}>",
            draft_id.trim().trim_matches(['<', '>'])
        )))
        .envelope(envelope);
    with_body(builder, out)
}

fn headers(account: &AccountConfig, out: &Outgoing) -> Result<lettre::message::MessageBuilder> {
    let mut builder = Message::builder()
        .from(mailbox(&Address {
            name: Some(account.name.clone()),
            email: account.email.clone(),
        })?)
        .subject(&out.subject);
    for a in &out.to {
        builder = builder.to(mailbox(a)?);
    }
    for a in &out.cc {
        builder = builder.cc(mailbox(a)?);
    }
    for a in &out.bcc {
        builder = builder.bcc(mailbox(a)?);
    }
    let bracket = |id: &str| format!("<{}>", id.trim().trim_matches(['<', '>']));
    if let Some(id) = &out.in_reply_to {
        builder = builder.in_reply_to(bracket(id));
    }
    let mut chain: Vec<String> = out.references.iter().map(|r| bracket(r)).collect();
    if let Some(id) = &out.in_reply_to
        && !chain.contains(&bracket(id))
    {
        chain.push(bracket(id));
    }
    if !chain.is_empty() {
        builder = builder.references(chain.join(" "));
    }
    Ok(builder)
}

pub async fn send(
    account: &AccountConfig,
    credential: &crate::imap::Credential,
    message: &Message,
) -> Result<()> {
    let server = &account.smtp;
    let tls = |host: &str| TlsParameters::new(host.to_owned());
    let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&server.host)
        .port(server.port)
        .tls(match server.security {
            Security::Tls => Tls::Wrapper(tls(&server.host)?),
            Security::StartTls => Tls::Required(tls(&server.host)?),
            Security::None => Tls::None,
        })
        .credentials(Credentials::new(
            account.username.clone(),
            match credential {
                crate::imap::Credential::Password(p) | crate::imap::Credential::Token(p) => {
                    p.clone()
                }
            },
        ))
        .authentication(match credential {
            crate::imap::Credential::Password(_) => vec![Mechanism::Plain, Mechanism::Login],
            crate::imap::Credential::Token(_) => vec![Mechanism::Xoauth2],
        })
        .timeout(Some(std::time::Duration::from_secs(60)))
        .build();
    tracing::debug!(host = server.host, port = server.port, security = ?server.security, "SMTP sending");
    match transport.send(message.clone()).await {
        Ok(response) => {
            tracing::info!(host = server.host, code = %response.code(), "SMTP accepted message");
            Ok(())
        }
        Err(e) => {
            tracing::warn!(host = server.host, "SMTP send failed: {e}");
            Err(e.into())
        }
    }
}

fn mailbox(a: &Address) -> Result<Mailbox> {
    let email = a
        .email
        .parse()
        .map_err(|e| Error::Message(format!("{}: {e}", a.email)))?;
    Ok(Mailbox::new(
        a.name.clone().filter(|n| !n.is_empty()),
        email,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::guess_config;

    #[test]
    fn invitation_answers_carry_the_calendar_part() {
        let account = crate::config::guess_config("Bob", "bob@example.org");
        let out = Outgoing {
            to: vec![Address {
                name: None,
                email: "ada@example.org".into(),
            }],
            subject: "Accepted: Design review".into(),
            text: "Bob has accepted.".into(),
            calendar: Some("BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nEND:VCALENDAR\r\n".into()),
            ..Default::default()
        };
        let raw = String::from_utf8(build(&account, &out).unwrap().formatted()).unwrap();
        assert!(raw.contains("multipart/alternative"));
        assert!(raw.contains("text/calendar; method=REPLY"));
        assert!(raw.contains("METHOD:REPLY"));
    }

    #[test]
    fn builds_reply_with_headers() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            to: vec![Address {
                name: Some("Ada".into()),
                email: "ada@example.org".into(),
            }],
            subject: "Re: notes".into(),
            text: "Thanks!".into(),
            in_reply_to: Some("abc@example.org".into()),
            references: vec!["root@example.org".into()],
            ..Default::default()
        };
        let raw = String::from_utf8(build(&account, &out).unwrap().formatted()).unwrap();
        assert!(raw.contains("From: Me <me@example.org>"));
        assert!(raw.contains("To: Ada <ada@example.org>"));
        assert!(raw.contains("In-Reply-To: <abc@example.org>"));
        assert!(raw.contains("References: <root@example.org> <abc@example.org>"));
        assert!(raw.contains("Thanks!"));
    }

    #[test]
    fn drafts_need_no_recipients_and_keep_their_id() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            subject: "Unfinished".into(),
            text: "Half a thought".into(),
            ..Default::default()
        };
        assert!(
            build(&account, &out).is_err(),
            "a real message needs a recipient"
        );
        let raw = String::from_utf8(
            build_draft(&account, &out, "d1@example.org")
                .unwrap()
                .formatted(),
        )
        .unwrap();
        assert!(raw.contains("Message-ID: <d1@example.org>"));
        assert!(raw.contains("Half a thought"));
    }

    #[test]
    fn formatted_messages_carry_html_and_plain_text() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            to: vec![Address {
                name: None,
                email: "ada@example.org".into(),
            }],
            text: "**hi**".into(),
            html: Some("<p><strong>hi</strong></p>".into()),
            ..Default::default()
        };
        let raw = String::from_utf8(build(&account, &out).unwrap().formatted()).unwrap();
        assert!(raw.contains("multipart/alternative"));
        assert!(raw.contains("text/plain") && raw.contains("text/html"));
        assert!(raw.contains("<strong>hi</strong>"));
    }

    #[test]
    fn attachments_go_out_as_mixed_parts() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            to: vec![Address {
                name: None,
                email: "ada@example.org".into(),
            }],
            text: "See attached".into(),
            attachments: vec![crate::models::OutgoingAttachment {
                name: "report.pdf".into(),
                mime_type: "application/pdf".into(),
                data: std::sync::Arc::new(b"%PDF-1.4 test".to_vec()),
            }],
            ..Default::default()
        };
        let raw = String::from_utf8(build(&account, &out).unwrap().formatted()).unwrap();
        assert!(raw.contains("multipart/mixed"));
        assert!(raw.contains("application/pdf"));
        assert!(raw.contains("report.pdf"));
        // The parser sees it as an attachment again.
        let parsed = crate::parse::body(1, raw.as_bytes());
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(parsed.attachments[0].name, "report.pdf");
        let (name, mime, data) = crate::parse::attachment(raw.as_bytes(), 0).unwrap();
        assert_eq!(
            (name.as_str(), mime.as_str(), data.as_slice()),
            ("report.pdf", "application/pdf", &b"%PDF-1.4 test"[..])
        );
        assert!(parsed.text.contains("See attached"));
        assert_eq!(
            crate::models::guess_mime("Q3.XLSX"),
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        );
    }

    #[test]
    fn rejects_bad_address() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            to: vec![Address {
                name: None,
                email: "not an address".into(),
            }],
            ..Default::default()
        };
        assert!(build(&account, &out).is_err());
    }
}
