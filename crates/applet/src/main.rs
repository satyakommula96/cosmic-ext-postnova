// SPDX-License-Identifier: GPL-3.0-only

//! COSMIC panel applet: a mail icon with the inboxes' unread count, which
//! opens COSMIC Mail when clicked.
//!
//! The count is read from COSMIC Mail's database (read-only) at start and
//! every half minute, and follows the app at once through the launcher
//! badge signal it sends (`com.canonical.Unity.LauncherEntry`).

use std::time::Duration;

use cosmic::Element;
use cosmic::app::{Core, Task};
use cosmic::iced::{Alignment, Subscription};
use cosmic::widget;
use futures::StreamExt;

const APP_ID: &str = "io.github.satyakommula96.CosmicMail.Applet";
const MAIL_ID: &str = "io.github.satyakommula96.CosmicMail";
const REFRESH: Duration = Duration::from_secs(30);

fn main() -> cosmic::iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();
    cosmic::applet::run::<Applet>(())
}

struct Applet {
    core: Core,
    unread: u32,
}

#[derive(Debug, Clone)]
enum Message {
    /// The count from the database.
    Refresh,
    /// The count COSMIC Mail just announced.
    Count(u32),
    Open,
}

impl cosmic::Application for Applet {
    type Executor = cosmic::SingleThreadExecutor;
    type Flags = ();
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, _flags: ()) -> (Self, Task<Message>) {
        let unread = inbox_unread().unwrap_or(0);
        (Self { core, unread }, Task::none())
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Refresh => {
                if let Some(n) = inbox_unread() {
                    self.unread = n;
                }
            }
            Message::Count(n) => {
                tracing::debug!(n, "COSMIC Mail announced its unread count");
                self.unread = n;
            }
            Message::Open => open_mail(),
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let applet = &self.core.applet;
        let button: Element<'_, Message> = if self.unread == 0 {
            applet
                .icon_button("mail-read-symbolic")
                .on_press(Message::Open)
                .into()
        } else {
            let (size, _) = applet.suggested_size(true);
            let (h_pad, _) = applet.suggested_padding(true);
            widget::button::custom(
                widget::row::with_capacity(2)
                    .spacing(4)
                    .align_y(Alignment::Center)
                    .push(
                        widget::icon::from_name("mail-unread-symbolic")
                            .symbolic(true)
                            .size(size),
                    )
                    .push(applet.text(count_label(self.unread))),
            )
            .padding([0, h_pad])
            .class(cosmic::theme::Button::AppletIcon)
            .on_press(Message::Open)
            .into()
        };
        let tip = if self.unread == 0 {
            "COSMIC Mail".to_owned()
        } else {
            format!("COSMIC Mail: {} unread", self.unread)
        };
        applet
            .applet_tooltip(button, tip, false, |_| Message::Refresh, None)
            .into()
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            cosmic::iced::time::every(REFRESH).map(|_| Message::Refresh),
            Subscription::run(|| announced_counts().map(Message::Count)),
        ])
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

/// "3", or "99+" for many.
fn count_label(n: u32) -> String {
    if n > 99 {
        "99+".to_owned()
    } else {
        n.to_string()
    }
}

/// Unread messages in the inboxes, from COSMIC Mail's database. `None`
/// when it cannot be read (not set up yet).
fn inbox_unread() -> Option<u32> {
    let path = dirs::data_dir()?.join("cosmic-mail").join("mail.sqlite3");
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(Duration::from_secs(2)).ok()?;
    conn.query_row(
        "SELECT COUNT(*) FROM messages m JOIN folders f ON f.id = m.folder_id
         WHERE f.role = 'inbox' AND m.unread",
        [],
        |r| r.get(0),
    )
    .map_err(|e| tracing::debug!("could not read the unread count: {e}"))
    .ok()
}

/// Opens COSMIC Mail, or brings its window up when it is already running
/// (it is a single-instance app).
fn open_mail() {
    match std::process::Command::new("cosmic-mail").spawn() {
        // Reaped off the UI thread; the launch hands over and exits.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => tracing::warn!("could not start COSMIC Mail: {e}"),
    }
}

/// Counts COSMIC Mail sends on the session bus as it changes.
fn announced_counts() -> impl futures::Stream<Item = u32> {
    futures::stream::once(async {
        match listen().await {
            Ok(stream) => stream,
            Err(e) => {
                tracing::info!("not following COSMIC Mail's count: {e}");
                futures::stream::empty().boxed()
            }
        }
    })
    .flatten()
}

async fn listen() -> zbus::Result<futures::stream::BoxStream<'static, u32>> {
    let connection = zbus::Connection::session().await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("com.canonical.Unity.LauncherEntry")
        .member("Update")
        .build()?;
    let messages = zbus::MessageStream::for_match_rule(rule, &connection, None).await?;
    let app_uri = format!("application://{MAIL_ID}.desktop");
    Ok(messages
        .filter_map(move |message| {
            let app_uri = app_uri.clone();
            async move {
                let message = message.ok()?;
                let (uri, properties): (
                    String,
                    std::collections::HashMap<String, zbus::OwnedVariant>,
                ) = message.body().deserialize().ok()?;
                if uri != app_uri {
                    return None;
                }
                let count = properties.get("count")?;
                i64::try_from(count)
                    .ok()
                    .map(|n| n.clamp(0, u32::MAX.into()) as u32)
            }
        })
        .boxed())
}

#[cfg(test)]
mod tests {
    use super::count_label;

    #[test]
    fn counts_are_short() {
        assert_eq!(count_label(7), "7");
        assert_eq!(count_label(120), "99+");
    }
}
