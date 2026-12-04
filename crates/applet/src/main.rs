// SPDX-License-Identifier: GPL-3.0-only

//! COSMIC panel applet: Postnova's icon with the inboxes' unread count.
//! Clicking it shows the newest unread messages (click one to read it) and
//! New message, Check for new mail, Open Postnova and Quit Postnova
//! (which stops its background checks too).
//!
//! The mail comes from Postnova's database (read-only), read at start,
//! every half minute and when the popup opens; the count also follows the
//! app at once through the launcher badge signal it sends
//! (`com.canonical.Unity.LauncherEntry`). Actions start `cosmic-ext-postnova` with
//! an option, which a running app receives (it is a single-instance app).

use std::time::Duration;

use cosmic::Element;
use cosmic::app::{Core, Task};
use cosmic::iced::window::Id;
use cosmic::iced::{Alignment, Length, Rectangle, Subscription};
use cosmic::surface::action::{app_popup, destroy_popup};
use cosmic::widget;
use futures::StreamExt;

const APP_ID: &str = "io.github.satyakommula96.Postnova.Applet";
const MAIL_ID: &str = "io.github.satyakommula96.Postnova";
const REFRESH: Duration = Duration::from_secs(30);
/// Unread messages listed in the popup.
const RECENT: usize = 5;
/// Postnova's own symbolic icon (an envelope): the icon theme's mail
/// status icons are plain circles in COSMIC's theme.
const ICON: &[u8] = include_bytes!(
    "../../../resources/icons/hicolor/symbolic/apps/io.github.satyakommula96.Postnova-symbolic.svg"
);

fn main() -> cosmic::iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();
    cosmic::applet::run::<Applet>(())
}

/// An unread message, for the popup.
#[derive(Debug, Clone, PartialEq)]
struct Unread {
    id: i64,
    from: String,
    subject: String,
    date: chrono::DateTime<chrono::Local>,
}

/// What the database says.
#[derive(Debug, Clone, Default, PartialEq)]
struct Mail {
    count: u32,
    recent: Vec<Unread>,
}

struct Applet {
    core: Core,
    mail: Mail,
    popup: Option<Id>,
    /// Whether Postnova is running (it owns its name on the session bus).
    /// When it is not, no mail is checked and the count may be old.
    running: bool,
}

#[derive(Debug, Clone)]
enum Message {
    /// Read the database again.
    Refresh,
    /// The count Postnova just announced.
    Count(u32),
    /// Postnova started or stopped.
    Running(bool),
    Surface(cosmic::surface::Action<Message>),
    PopupClosed(Id),
    /// Run `cosmic-ext-postnova` with these options, closing the popup.
    Launch(Vec<String>),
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
        let mail = read_mail().unwrap_or_default();
        (
            Self {
                core,
                mail,
                popup: None,
                // Until the bus says otherwise.
                running: true,
            },
            Task::none(),
        )
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Refresh => {
                if let Some(mail) = read_mail() {
                    self.mail = mail;
                }
            }
            Message::Count(n) => {
                tracing::debug!(n, "Postnova announced its unread count");
                // The list catches up when it is next read.
                if n != self.mail.count {
                    self.mail.count = n;
                    if let Some(mail) = read_mail() {
                        self.mail = mail;
                    }
                }
            }
            Message::Running(running) => {
                tracing::debug!(running, "Postnova running");
                self.running = running;
            }
            Message::Surface(action) => {
                return cosmic::task::message(cosmic::Action::Surface(action));
            }
            Message::PopupClosed(id) => {
                if self.popup == Some(id) {
                    self.popup = None;
                }
            }
            Message::Launch(args) => {
                launch(&args);
                if let Some(id) = self.popup.take() {
                    return self.update(Message::Surface(destroy_popup(id)));
                }
            }
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let applet = &self.core.applet;
        let (size, _) = applet.suggested_size(true);
        let (h_pad, v_pad) = applet.suggested_padding(true);
        let mut icon = widget::icon::from_svg_bytes(ICON);
        icon.symbolic = true;
        let mut content = widget::row::with_capacity(2)
            .spacing(4)
            .align_y(Alignment::Center)
            .push(widget::icon(icon).size(size));
        if self.mail.count > 0 {
            content = content.push(applet.text(count_label(self.mail.count)));
        }
        let popup = self.popup;
        let button = widget::button::custom(content)
            .padding([v_pad, h_pad])
            .class(cosmic::theme::Button::AppletIcon)
            .on_press_with_rectangle(move |offset, bounds| match popup {
                Some(id) => Message::Surface(destroy_popup(id)),
                None => Message::Surface(app_popup::<Applet>(
                    |_| Default::default(),
                    move |state: &mut Applet| {
                        // Fresh mail when the popup opens.
                        if let Some(mail) = read_mail() {
                            state.mail = mail;
                        }
                        let id = Id::unique();
                        state.popup = Some(id);
                        let mut settings = state.core.applet.get_popup_settings(
                            state
                                .core
                                .main_window_id()
                                .expect("the panel button's window"),
                            id,
                            None,
                            None,
                            None,
                        );
                        settings.positioner.anchor_rect = Rectangle {
                            x: (bounds.x - offset.x) as i32,
                            y: (bounds.y - offset.y) as i32,
                            width: bounds.width as i32,
                            height: bounds.height as i32,
                        };
                        settings
                    },
                    Some(Box::new(|state: &Applet| {
                        Element::from(state.core.applet.popup_container(state.popup_view()))
                            .map(cosmic::Action::App)
                    })),
                )),
            });
        let mut tip = if self.mail.count == 0 {
            "Postnova".to_owned()
        } else {
            format!("Postnova: {} unread", self.mail.count)
        };
        if !self.running {
            tip.push_str(" (not running)");
        }
        applet
            .applet_tooltip(button, tip, self.popup.is_some(), Message::Surface, None)
            .into()
    }

    fn view_window(&self, _id: Id) -> Element<'_, Message> {
        // Popups are drawn by their own view (see `view`).
        widget::space::horizontal().into()
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            cosmic::iced::time::every(REFRESH).map(|_| Message::Refresh),
            Subscription::run(|| announced_counts().map(Message::Count)),
            Subscription::run(|| running_changes().map(Message::Running)),
        ])
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

impl Applet {
    /// The popup: newest unread messages, then actions.
    fn popup_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let launch =
            |args: &[&str]| Message::Launch(args.iter().map(|a| (*a).to_owned()).collect());
        let menu_item = |icon: &'static str, label: &'static str, message: Message| {
            widget::button::custom(
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .align_y(Alignment::Center)
                    .push(widget::icon::from_name(icon).size(16))
                    .push(widget::text::body(label)),
            )
            .class(cosmic::theme::Button::MenuItem)
            .padding([spacing.space_xxs, spacing.space_s])
            .width(Length::Fill)
            .on_press(message)
        };
        let heading = match self.mail.count {
            0 => "No unread mail".to_owned(),
            1 => "1 unread message".to_owned(),
            n => format!("{n} unread messages"),
        };
        let mut column = widget::column::with_capacity(RECENT + 6)
            .spacing(spacing.space_xxxs)
            .padding([spacing.space_xs, 0])
            .width(Length::Fixed(340.0))
            .push(
                widget::container(widget::text::heading(heading))
                    .padding([spacing.space_xxs, spacing.space_s]),
            );
        if !self.running {
            column = column.push(
                widget::container(widget::text::caption(
                    "Postnova is not running, so new mail is not being checked.",
                ))
                .padding([0, spacing.space_s, spacing.space_xxs, spacing.space_s]),
            );
        }
        for m in &self.mail.recent {
            column = column.push(
                widget::button::custom(
                    widget::column::with_capacity(2)
                        .push(
                            widget::row::with_capacity(2)
                                .spacing(spacing.space_xs)
                                .push(
                                    widget::text::body(m.from.clone())
                                        .font(cosmic::font::semibold())
                                        .wrapping(cosmic::iced::widget::text::Wrapping::None)
                                        .width(Length::Fill),
                                )
                                .push(widget::text::caption(when(m.date))),
                        )
                        .push(
                            widget::text::caption(m.subject.clone())
                                .wrapping(cosmic::iced::widget::text::Wrapping::None),
                        ),
                )
                .class(cosmic::theme::Button::MenuItem)
                .padding([spacing.space_xxs, spacing.space_s])
                .width(Length::Fill)
                .on_press(launch(&["--open", &m.id.to_string()])),
            );
        }
        if self.mail.count as usize > self.mail.recent.len() && !self.mail.recent.is_empty() {
            let more = self.mail.count as usize - self.mail.recent.len();
            column = column.push(
                widget::container(widget::text::caption(format!("and {more} more")))
                    .padding([0, spacing.space_s]),
            );
        }
        column
            .push(widget::divider::horizontal::light())
            .push(menu_item(
                "mail-message-new-symbolic",
                "New message",
                launch(&["--compose"]),
            ))
            .push(menu_item(
                "view-refresh-symbolic",
                "Check for new mail",
                launch(&["--refresh"]),
            ))
            .push(menu_item(
                "mail-folder-inbox-symbolic",
                "Open Postnova",
                launch(&[]),
            ))
            .push_maybe(self.running.then(widget::divider::horizontal::light))
            .push_maybe(self.running.then(|| {
                menu_item(
                    "application-exit-symbolic",
                    "Quit Postnova",
                    launch(&["--quit"]),
                )
            }))
            .into()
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

/// "14:05" today, else "Mon 3".
fn when(date: chrono::DateTime<chrono::Local>) -> String {
    if date.date_naive() == chrono::Local::now().date_naive() {
        date.format("%H:%M").to_string()
    } else {
        date.format("%a %-d").to_string()
    }
}

/// Unread inbox mail from Postnova's database. `None` when it cannot be
/// read (not set up yet).
fn read_mail() -> Option<Mail> {
    let data = dirs::data_dir()?;
    // Before the app first starts as Postnova, its cache is still in the old
    // folder ("COSMIC Mail").
    let path = [data.join("postnova"), data.join("cosmic-mail")]
        .into_iter()
        .map(|dir| dir.join("mail.sqlite3"))
        .find(|p| p.exists())?;
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(Duration::from_secs(2)).ok()?;
    mail_in(&conn)
        .map_err(|e| tracing::debug!("could not read unread mail: {e}"))
        .ok()
}

fn mail_in(conn: &rusqlite::Connection) -> rusqlite::Result<Mail> {
    const INBOX_UNREAD: &str = "FROM messages m JOIN folders f ON f.id = m.folder_id
                                WHERE f.role = 'inbox' AND m.unread";
    let count: u32 =
        conn.query_row(&format!("SELECT COUNT(*) {INBOX_UNREAD}"), [], |r| r.get(0))?;
    let mut stmt = conn.prepare(&format!(
        "SELECT m.id, m.from_addr, m.subject, m.date {INBOX_UNREAD} ORDER BY m.date DESC LIMIT {RECENT}"
    ))?;
    let recent = stmt
        .query_map([], |r| {
            let from: String = r.get(1)?;
            let date: i64 = r.get(3)?;
            Ok(Unread {
                id: r.get(0)?,
                from: sender(&from),
                subject: r.get(2)?,
                date: chrono::DateTime::from_timestamp(date, 0)
                    .unwrap_or_default()
                    .with_timezone(&chrono::Local),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Mail { count, recent })
}

/// The name in a stored address (`{"name": …, "email": …}`), or its email.
fn sender(json: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    value["name"]
        .as_str()
        .filter(|n| !n.trim().is_empty())
        .or_else(|| value["email"].as_str())
        .unwrap_or_default()
        .to_owned()
}

/// Starts `cosmic-ext-postnova` with `args`; it hands them to a running app.
fn launch(args: &[String]) {
    match std::process::Command::new("cosmic-ext-postnova")
        .args(args)
        .spawn()
    {
        // Reaped off the UI thread; the launch hands over and exits.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => tracing::warn!("could not start Postnova: {e}"),
    }
}

/// Counts Postnova sends on the session bus as it changes.
fn announced_counts() -> impl futures::Stream<Item = u32> {
    futures::stream::once(async {
        match listen().await {
            Ok(stream) => stream,
            Err(e) => {
                tracing::info!("not following Postnova's count: {e}");
                futures::stream::empty().boxed()
            }
        }
    })
    .flatten()
}

/// Whether Postnova is running: now, then each time it starts or stops.
fn running_changes() -> impl futures::Stream<Item = bool> {
    futures::stream::once(async {
        match watch_running().await {
            Ok(stream) => stream,
            Err(e) => {
                tracing::info!("not following whether Postnova runs: {e}");
                futures::stream::empty().boxed()
            }
        }
    })
    .flatten()
}

async fn watch_running() -> zbus::Result<futures::stream::BoxStream<'static, bool>> {
    let connection = zbus::Connection::session().await?;
    let bus = zbus::fdo::DBusProxy::new(&connection).await?;
    let name = zbus::names::BusName::try_from(MAIL_ID)?;
    // Subscribe first, so a start between the two is not missed.
    let changes = bus
        .receive_name_owner_changed_with_args(&[(0, MAIL_ID)])
        .await?;
    let now = bus.name_has_owner(name).await?;
    Ok(futures::stream::once(async move { now })
        .chain(changes.filter_map(|signal| async move {
            let args = signal.args().ok()?;
            Some(args.new_owner().is_some())
        }))
        .boxed())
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
    use super::*;

    #[test]
    fn counts_are_short() {
        assert_eq!(count_label(7), "7");
        assert_eq!(count_label(120), "99+");
    }

    #[test]
    fn reads_unread_inbox_mail() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"CREATE TABLE folders (id INTEGER PRIMARY KEY, role TEXT);
               CREATE TABLE messages (id INTEGER PRIMARY KEY, folder_id INTEGER, from_addr TEXT,
                                      subject TEXT, date INTEGER, unread INTEGER);
               INSERT INTO folders VALUES (1, 'inbox'), (2, NULL);
               INSERT INTO messages VALUES
                 (10, 1, '{"name":"Ada Lovelace","email":"ada@x.org"}', 'Old', 100, 1),
                 (11, 1, '{"name":null,"email":"bob@y.org"}', 'New', 200, 1),
                 (12, 1, '{"name":"Read","email":"r@x.org"}', 'Seen', 300, 0),
                 (13, 2, '{"name":"Label","email":"l@x.org"}', 'Elsewhere', 400, 1);"#,
        )
        .unwrap();
        let mail = mail_in(&conn).unwrap();
        assert_eq!(mail.count, 2);
        let list: Vec<(i64, &str, &str)> = mail
            .recent
            .iter()
            .map(|m| (m.id, m.from.as_str(), m.subject.as_str()))
            .collect();
        assert_eq!(
            list,
            [(11, "bob@y.org", "New"), (10, "Ada Lovelace", "Old")]
        );
    }
}
