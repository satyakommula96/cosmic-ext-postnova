// SPDX-License-Identifier: GPL-3.0-only

//! New-mail notifications through the desktop's notification service
//! (`org.freedesktop.Notifications`, provided by cosmic-notifications on
//! COSMIC). Clicking one opens the message.

use mail_core::models::{Account, AccountId, MessageId, MessageSummary};
use notify_rust::{Hint, Notification, Timeout};

use crate::app::{APP_ID, Message};
use crate::fl;

/// More than this many new messages are summarised in one notification.
const MAX_SEPARATE: usize = 3;
const BODY_CHARS: usize = 120;

/// Shows notifications for `messages`; each task resolves when its
/// notification is clicked or dismissed.
pub fn new_mail(account: &Account, messages: &[MessageSummary]) -> Vec<cosmic::app::Task<Message>> {
    if messages.len() > MAX_SEPARATE {
        let summary = fl!("new-messages", count = messages.len());
        return vec![show(
            account.id,
            None,
            summary,
            account.config.email.clone(),
        )];
    }
    messages
        .iter()
        .map(|m| {
            let mut body = m.subject.clone();
            if !m.preview.is_empty() {
                body.push('\n');
                body.extend(m.preview.chars().take(BODY_CHARS));
            }
            show(account.id, Some(m.id), m.from.display().to_owned(), body)
        })
        .collect()
}

fn show(
    account: AccountId,
    message: Option<MessageId>,
    summary: String,
    body: String,
) -> cosmic::app::Task<Message> {
    cosmic::task::future(async move {
        let result = tokio::task::spawn_blocking(move || {
            let handle = build(&summary, &body).show()?;
            let mut clicked = false;
            handle.wait_for_action(|action| clicked = action == "default");
            Ok::<_, notify_rust::error::Error>(clicked)
        })
        .await;
        match result {
            Ok(Ok(true)) => Message::NotificationClicked(account, message),
            Ok(Ok(false)) => Message::Done(Ok(())),
            Ok(Err(e)) => {
                tracing::warn!("could not show notification: {e}");
                Message::Done(Ok(()))
            }
            Err(e) => {
                tracing::warn!("notification task failed: {e}");
                Message::Done(Ok(()))
            }
        }
    })
}

fn build(summary: &str, body: &str) -> Notification {
    let mut n = Notification::new();
    n.appname(&fl!("app-title"))
        .icon(APP_ID)
        .summary(summary)
        .body(&escape(body))
        .action("default", &fl!("open"))
        .hint(Hint::Category("email.arrived".into()))
        .hint(Hint::DesktopEntry(APP_ID.into()))
        .timeout(Timeout::Default);
    n
}

/// `cosmic-mail --test-notification`: shows a sample and reports the result.
pub fn test() -> Result<(), notify_rust::error::Error> {
    let info = notify_rust::get_server_information()?;
    println!(
        "notification server: {} {} ({})",
        info.name, info.version, info.vendor
    );
    let handle = build(
        "Ada Lovelace",
        "Test notification from COSMIC Mail\nClick to check actions work.",
    )
    .show()?;
    println!("shown (id {}); waiting for click or dismiss…", handle.id());
    handle.wait_for_action(|action| println!("action: {action}"));
    Ok(())
}

/// Notification bodies may contain simple markup; show text as typed.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
