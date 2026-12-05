// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::time::Duration;

use cosmic::app::context_drawer::{self, ContextDrawer};
use cosmic::app::{Core, Task};
use cosmic::iced::{Alignment, Length, Subscription};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::MailService;
use mail_core::events::Event;
use mail_core::models::*;
use mail_core::service::Destination;

use crate::fl;
use crate::pages::add_account::{self, Form};
use crate::pages::composer::{self, Composer};
use crate::pages::html_view::{PageState, ReadyPage};
use crate::pages::sidebar::{self, Mailbox};
use crate::pages::{message_list, reader};
use crate::settings::Settings;
use mail_core::compose::ReplyKind;

pub const APP_ID: &str = "io.github.satyakommula96.Postnova";
const LIST_LIMIT: usize = 500;
const SYNC_INTERVAL: Duration = Duration::from_secs(5 * 60);
const LOOKUP_DEBOUNCE: Duration = Duration::from_millis(700);
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);
/// How far (in logical pixels) the pointer moves with the button down
/// before a click on a message becomes a drag that selects text.
const DRAG_DISTANCE: f32 = 6.0;
/// Work on the UI thread longer than this is logged: the window cannot
/// respond meanwhile.
const SLOW_UI: Duration = Duration::from_millis(50);

/// Slow updates are logged unless `POSTNOVA_SLOW_LOG=0`.
fn slow_log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("POSTNOVA_SLOW_LOG").map_or(true, |v| v != "0"))
}

/// Ends the process once Postnova's own work is done. Letting the windowing
/// and graphics libraries tear down could crash (a segfault after the
/// window closed); nothing of ours needs it: settings still being written
/// are waited for, the log is written straight to its file, and the
/// database is consistent without being closed.
fn exit_now() -> ! {
    crate::settings::Settings::flush();
    tracing::info!("Postnova quitting");
    std::process::exit(0)
}

/// Decodes `%XX` escapes (as in `mailto:` addresses).
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = text.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod percent_tests {
    #[test]
    fn mailto_addresses_are_decoded() {
        assert_eq!(
            super::percent_decode("j%2Edoe%40example.com"),
            "j.doe@example.com"
        );
        assert_eq!(
            super::percent_decode("plain@example.com"),
            "plain@example.com"
        );
        assert_eq!(super::percent_decode("odd%zz"), "odd%zz");
    }
}

/// A message's variant name, without the data it carries.
fn message_kind(message: &Message) -> String {
    let text = format!("{message:?}");
    let end = text.find(['(', ' ', '{']).unwrap_or(text.len());
    text[..end].to_owned()
}
/// Drafts save this long after typing stops.
const AUTOSAVE_AFTER: Duration = Duration::from_secs(10);
const SEARCH_LIMIT: usize = 300;
/// Bodies loaded when a conversation opens (newest first).
const CONVERSATION_PRELOAD: usize = 25;

pub enum BodyState {
    Loading,
    /// The body, its blocks for the simple view, and the blocks of just the
    /// new text when the message quotes earlier ones.
    Loaded(
        MessageBody,
        Vec<mail_core::document::Block>,
        Option<Vec<mail_core::document::Block>>,
    ),
    Failed(String),
}

impl BodyState {
    /// Parses the body for display (HTML when present, else plain text).
    fn loaded(body: MessageBody) -> Self {
        let blocks = match &body.html {
            Some(html) => mail_core::document::from_html(html),
            None => mail_core::document::from_plain(&body.text),
        };
        let reply_only = match &body.html {
            Some(html) => mail_core::document::strip_quoted_html(html)
                .map(|h| mail_core::document::from_html(&h)),
            None => {
                let fresh = mail_core::parse::strip_quoted(&body.text);
                (!fresh.is_empty() && fresh.trim() != body.text.trim())
                    .then(|| mail_core::document::from_plain(&fresh))
            }
        };
        BodyState::Loaded(body, blocks, reply_only)
    }
}

/// What a deferred list action does when its undo window closes.
#[derive(Debug, Clone, Copy)]
enum PendingKind {
    Move(Destination),
    Delete,
    /// Mark all as read: shown read at once, flagged on the server after.
    MarkRead,
}

/// An archive/move/delete waiting out its undo window.
struct Pending {
    generation: u64,
    ids: Vec<MessageId>,
    kind: PendingKind,
}

/// How long Undo is offered before an action reaches the server.
const UNDO_WINDOW: Duration = Duration::from_secs(5);

/// A message sent from the composer, waiting out its undo window.
struct Outgoing {
    generation: u64,
    composer: Composer,
    /// Handed to the server; it can no longer be undone.
    sending: bool,
}

mod compose;
mod keys;
mod mailbox;
mod panels;
mod rendering;
mod settings_page;
mod tabs;
mod window;

pub use crate::shortcuts::Shortcut;
use crate::shortcuts::shortcut_for;

/// Narrows the message list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListFilter {
    #[default]
    All,
    Unread,
    Starred,
}

/// A draggable column divider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Splitter {
    /// Between the sidebar and the message list.
    Sidebar,
    /// Between the message list and the reader.
    List,
}

/// Width of a draggable divider, in logical pixels.
const SPLITTER: f32 = 7.0;
const SIDEBAR_RANGE: (f32, f32) = (200.0, 440.0);
const LIST_MIN: f32 = 300.0;
/// Room always left for the reader while resizing.
const READER_MIN: f32 = 360.0;

/// Command-line options.
#[derive(Debug, Clone, Default)]
pub struct Flags {
    /// Start without a window (at login).
    pub hidden: bool,
    /// A `mailto:` link to write a message to (the app is the desktop's
    /// mail handler).
    pub mailto: Option<String>,
    /// `--compose`: start a new message.
    pub compose: bool,
    /// `--open <id>`: show this message (from the panel applet).
    pub open: Option<MessageId>,
    /// `--refresh`: check for new mail, without showing the window.
    pub refresh: bool,
    /// `--quit`: stop a running instance (from the panel applet).
    pub quit: bool,
    /// `open` as typed, handed to a running instance.
    open_arg: Option<String>,
}

impl Flags {
    /// Reads the command line: `--background`, `--compose`, `--open <id>`,
    /// `--refresh`, or a `mailto:` link.
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Self {
        let mut flags = Self::default();
        let mut args = args.into_iter().peekable();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                crate::background::FLAG => flags.hidden = true,
                "--compose" => flags.compose = true,
                "--refresh" => flags.refresh = true,
                "--quit" => flags.quit = true,
                "--open" => {
                    flags.open_arg = args.next();
                    flags.open = flags.open_arg.as_deref().and_then(|id| id.parse().ok());
                }
                a if a
                    .get(..7)
                    .is_some_and(|s| s.eq_ignore_ascii_case("mailto:")) =>
                {
                    flags.mailto = Some(arg);
                }
                _ => {}
            }
        }
        flags
    }

    /// Starts without a window: login start, or just a mail check.
    pub fn without_window(&self) -> bool {
        (self.hidden || self.refresh || self.quit)
            && self.mailto.is_none()
            && !self.compose
            && self.open.is_none()
    }
}

/// Action sent to an already running instance by a hidden start: it has
/// nothing to show, so the running instance ignores it.
const HIDDEN_ACTION: &str = "background";
/// Action sent to an already running instance for a new message, with a
/// `mailto:` link as its argument when there is one.
const COMPOSE_ACTION: &str = "compose";
/// Action to show a message; its id is the argument.
const OPEN_ACTION: &str = "open";
/// Action to check for new mail.
const REFRESH_ACTION: &str = "refresh";
/// Action to quit, background checks included.
const QUIT_ACTION: &str = "quit";

impl cosmic::app::CosmicFlags for Flags {
    type SubCommand = &'static str;
    type Args = Vec<String>;

    fn action(&self) -> Option<&Self::SubCommand> {
        if self.quit {
            Some(&QUIT_ACTION)
        } else if self.mailto.is_some() || self.compose {
            Some(&COMPOSE_ACTION)
        } else if self.open.is_some() {
            Some(&OPEN_ACTION)
        } else if self.refresh {
            Some(&REFRESH_ACTION)
        } else {
            self.hidden.then_some(&HIDDEN_ACTION)
        }
    }

    fn args(&self) -> Vec<&str> {
        match (&self.mailto, &self.open_arg) {
            (Some(url), _) => vec![url.as_str()],
            (None, Some(id)) if !self.compose => vec![id.as_str()],
            _ => Vec::new(),
        }
    }
}

/// The message that opens next with `j` / ↓, rendered while the current
/// one is read.
#[derive(Debug, Clone, Copy)]
struct Ahead {
    /// Newest message of the next conversation: the one shown expanded.
    id: MessageId,
    /// Conversation length (replies render without their quoted part).
    messages: usize,
    /// Its sender's remote images load without asking.
    trusted: bool,
}

/// Where the source and issues live.
const REPOSITORY: &str = "https://github.com/satyakommula96/postnova";

/// The header menu's entries (libcosmic's menu bar, as in the COSMIC app
/// template).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    NewMessage,
    Refresh,
    Settings,
    Quit,
}

impl cosmic::widget::menu::action::MenuAction for MenuAction {
    type Message = Message;

    fn message(&self) -> Message {
        match self {
            Self::NewMessage => Message::Compose(ComposeKind::New),
            Self::Refresh => Message::Refresh,
            Self::Settings => Message::OpenSettings,
            Self::Quit => Message::Quit,
        }
    }
}

/// A signed or encrypted message being checked, or the result.
#[derive(Debug, Clone)]
pub enum Secure {
    Opening,
    Opened {
        encrypted: bool,
        signature: Option<mail_core::crypto::SigStatus>,
    },
    Failed(String),
}

/// What the composer starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeKind {
    New,
    Reply(MessageId, ReplyKind),
    Forward(MessageId),
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The compositor asked to close a window (e.g. Super+Q).
    CloseRequested(cosmic::iced::window::Id),
    /// A window has closed.
    WindowClosed(cosmic::iced::window::Id),
    SetRunInBackground(bool),
    /// A retry while offline is due (its generation).
    RetrySync(u64),
    /// Retry now, from the offline bar.
    RetryNow,
    /// Typing in the chat view's reply bar.
    QuickReplyEdit(String),
    /// Send what is in the reply bar to everyone in the conversation.
    QuickReplySend,
    /// A settings tab was picked.
    SettingsTab(settings_page::SettingsTab),
    /// Show or hide the list of folders that can notify.
    ToggleNotifyFolders,
    SetFullHistory(bool),
    /// Show one message dark or light (or back to the setting).
    ToggleMessageTheme(MessageId),
    /// A popup (right-click menu) asks libcosmic to show or hide itself.
    Surface(cosmic::surface::Action<Message>),
    /// Copy an email address to the clipboard.
    CopyAddress(String),
    /// Write a new message to this address.
    ComposeTo(String),
    /// A signed or encrypted message was checked / opened.
    Unlocked(MessageId, Result<mail_core::crypto::Unlocked, String>),
    OpenOutbox,
    OutboxSendNow(i64),
    OutboxEdit(i64),
    OutboxCancel(i64),
    /// Answer the invitation in a message.
    RespondInvite(MessageId, mail_core::calendar::PartStat),
    InviteAnswered(MessageId, mail_core::calendar::PartStat, Result<(), String>),
    /// The computer woke up from suspend.
    Resumed,
    SetNotifyFolder(FolderId, bool),
    SetStartAtLogin(bool),
    Core(Event),
    Refresh,
    Done(Result<(), String>),
    Open(MessageId),
    /// Show or hide one message of the open conversation.
    ToggleExpand(MessageId),
    BodyLoaded(MessageId, Result<MessageBody, String>),
    BodiesLoaded(Vec<MessageBody>),
    SetUnread(MessageId, bool),
    SetFlagged(MessageId, bool),
    OpenAddAccount,
    CloseDrawer,
    Form(add_account::Msg),
    /// Debounce finished for lookup generation `u64`.
    StartLookup(u64),
    Discovered(u64, mail_core::autoconfig::Discovered),
    SubmitAccount,
    AccountAdded(Result<Account, String>),
    EditAccount(AccountId),
    AccountUpdated(Result<Account, String>),
    DismissNotice,
    /// A new-mail notification was clicked: its account, folder and
    /// message (none for a summary of several).
    NotificationClicked(AccountId, FolderId, Option<MessageId>),
    /// Reply was picked on a new-mail notification.
    NotificationReply(AccountId, FolderId, MessageId),
    Move(MessageId, Destination),
    Delete(MessageId),
    SyncAccount(AccountId),
    AskRemoveAccount(AccountId),
    /// Ask before deleting a folder (a label, on Gmail), then delete it.
    AskDeleteFolder(mail_core::models::FolderId),
    DeleteFolder(mail_core::models::FolderId),
    FolderDeleted(String, Result<(), String>),
    RemoveAccount(AccountId),
    CancelDialog,
    CloseSettings,
    /// Closes the account form (back to Settings, if it was open).
    CloseAccountForm,
    /// Settings, on the keyboard shortcuts tab.
    OpenHelp,
    OpenLink(String),
    Compose(ComposeKind),
    Composer(composer::Msg),
    /// Screenshot tour: show step `usize` ([`crate::screenshots`]).
    Tour(usize),
    /// Screenshot tour: capture the window for step `usize`.
    TourShot(usize),
    TourSaved(usize, cosmic::iced::window::Screenshot),
    /// What the keyring says for the message being written.
    KeysChecked(composer::KeyCheck, (bool, String)),
    /// The result of sending the outbox message of this generation: its
    /// account, and whether it was kept for later (no connection).
    Sent(u64, Result<(AccountId, bool), String>),
    /// The undo window of an outbox message closed: send it.
    SendNow(u64),
    UndoSend(u64),
    CloseToast(widget::ToastId),
    OpenSettings,
    /// Quit the app, even when it would keep running in the background.
    Quit,
    SetNotifications(bool),
    SetNotificationSound(bool),
    Search(String),
    /// Debounce finished for search generation `u64`.
    RunSearch(u64),
    SearchServer,
    ServerSearchDone(Result<usize, String>),
    SelectMailbox(Mailbox),
    /// The list read for an opened mailbox (`App::load_messages`), with
    /// the request's number.
    ListLoaded(u64, Vec<MessageSummary>),
    ToggleAccount(AccountId),
    ToggleAccountMenu(AccountId),
    FolderFilter(String),
    ToggleSidebar,
    /// Open the previous (-1) or next (+1) conversation in the list.
    Step(i32),
    CloseReader,
    Shortcut(Shortcut),
    CopyCode(String),
    LoadImages(MessageId),
    ToggleSimpleView(MessageId),
    ToggleActualSize(MessageId),
    ToggleQuoted(MessageId),
    ToggleSelectText(MessageId),
    SelectTextAction(MessageId, cosmic::iced::widget::text_editor::Action),
    CopyText(MessageId),
    AskUnsubscribe(MessageId),
    Unsubscribe(MessageId),
    Unsubscribed(Result<Option<String>, String>),
    Undo(u64),
    CommitPending(u64),
    /// A click in the message list (Ctrl/Shift pick several).
    ListClick(MessageId),
    ModifiersChanged(cosmic::iced::keyboard::Modifiers),
    ClearPicked,
    PickAll,
    /// Move picked conversations (`None` deletes them).
    BulkMove(Option<Destination>),
    BulkRead(bool),
    ToggleSelecting,
    MarkAllRead,
    MoveTo(MessageId, FolderId),
    OpenAttachment(MessageId, usize),
    /// Pick a key file and import it.
    ImportKey,
    /// Import the key attached to a message.
    ImportKeyAttachment(MessageId, usize),
    /// Key file name and contents to import (`None`: nothing picked).
    ImportKeyData(Option<Result<(String, Vec<u8>), String>>),
    KeyImported(Result<mail_core::crypto::Imported, String>),
    SaveAttachment(MessageId, usize),
    PreviewLoaded(MessageId, usize, Vec<u8>),
    PageHover(MessageId, cosmic::iced::Point),
    /// Left button down on a message body.
    PageClick(MessageId),
    /// Left button up on a message body: a click, unless it became a drag.
    PageRelease(MessageId),
    /// The renderer applied a selection to a page (render generation).
    PageSelected(MessageId, u64, Result<mail_render::Selection, String>),
    /// Copies the text selected in a rendered message.
    CopySelection,
    /// The pointer left a message body.
    PageLeave(MessageId),
    /// Whether the pointer over a page is on a link (for the cursor).
    HoverLink(MessageId, bool),
    /// Show a message as selectable text (a drag or a right click).
    SelectText(MessageId),
    /// Right click on a rendered page: copies the link under the pointer
    /// (just the address for an email link), else selects text.
    PageRightClick(MessageId),
    LinkToCopy(MessageId, Option<String>),
    /// Pointer over the subject, button down on it, and leaving it.
    SubjectHover(cosmic::iced::Point),
    SubjectPress(String),
    SubjectLeave,
    /// Show the subject as selectable text, or go back.
    SelectSubject(String),
    SubjectDone,
    SubjectAction(cosmic::iced::widget::text_editor::Action),
    PageRendered(
        MessageId,
        mail_render::Options,
        Result<mail_render::Page, String>,
    ),
    /// More strips of a long page, painted after its first screen.
    /// The render generation ([`mail_render::Page::generation`]) they
    /// belong to.
    PageStrips(MessageId, u64, Result<mail_render::Strips, String>),
    /// A window's new width (only the main window's is used).
    WindowResized(cosmic::iced::window::Id, f32),
    SetComposerWindow(bool),
    StartResize(Splitter),
    PointerMoved(f32),
    EndResize,
    ToggleRecipients(MessageId),
    /// The reader width stopped changing (debounce generation).
    SettleWidth(u64),
    SetCompactList(bool),
    SetEmailTheme(usize),
    SetChatView(bool),
    SetSenderLogos(bool),
    OpenInTab(MessageId),
    ToggleMoveMenu,
    ShowAllMessages,
    CloseMoveMenu,
    CloseTab(MessageId),
    LogoLoaded(String, Option<Vec<u8>>),
    SignatureAccount(usize),
    SignatureEdit(cosmic::iced::widget::text_editor::Action),
    SaveSignature,
    /// A draft was saved: its id, the result, and whether asked for.
    DraftSaved(String, Result<(), String>, bool),
    /// Autosave timer for edit generation `u64`.
    AutoSave(u64),
    EditDraft(MessageSummary, Result<MessageBody, String>),
    FilesAttached(Result<Vec<mail_core::models::OutgoingAttachment>, String>),
    ToggleFilters,
    /// Always load remote images from this sender (or domain when `true`).
    TrustImages(String, bool),
    ForgetTrustedImages,
    SetFilter(ListFilter),
}

pub struct App {
    core: Core,
    service: Result<MailService, String>,
    accounts: Vec<Account>,
    messages: Vec<MessageSummary>,
    /// The conversation head selected in the list.
    selected: Option<MessageId>,
    /// Messages of the open conversation, oldest first.
    conversation: Vec<MessageSummary>,
    bodies: HashMap<MessageId, BodyState>,
    expanded: HashSet<MessageId>,
    /// Syncs under way per account. A count, not a flag: a sync stopped
    /// for a new one may report after the new one has started.
    syncing: HashMap<AccountId, u32>,
    form: Option<Form>,
    notice: Option<String>,
    /// Folder roles, to offer the right actions (e.g. "Not junk").
    roles: HashMap<FolderId, FolderRole>,
    confirm_remove: Option<AccountId>,
    /// The folder waiting for "Delete folder?" to be answered.
    confirm_delete_folder: Option<mail_core::models::FolderId>,
    composer: Option<Composer>,
    settings: Settings,
    settings_open: bool,
    toasts: widget::toaster::Toasts<Message>,
    search: String,
    search_gen: u64,
    /// What the message list shows.
    active: Mailbox,
    folders: HashMap<AccountId, Vec<Folder>>,
    starred: u32,
    collapsed: HashSet<AccountId>,
    folder_filter: String,
    account_menu: Option<AccountId>,
    /// Selection mode in the message list (checkboxes; clicks pick).
    selecting: bool,
    show_sidebar: bool,
    renderer: mail_render::Renderer,
    /// Rendered HTML of open messages.
    pages: HashMap<MessageId, PageState>,
    /// Messages whose remote images the user allowed.
    remote_allowed: HashSet<MessageId>,
    /// HTML messages shown in the simple (native text) view.
    simple_view: HashSet<MessageId>,
    /// HTML messages shown at actual size (scrolling sideways).
    fit_width: HashSet<MessageId>,
    /// Replies whose quoted history is switched from its default (hidden
    /// in a conversation, shown in a lone reply).
    show_quoted: HashSet<MessageId>,
    /// Thumbnails of image attachments, and which have been requested.
    previews: HashMap<(MessageId, usize), widget::image::Handle>,
    /// Messages shown as selectable text.
    select_text: HashMap<MessageId, cosmic::iced::widget::text_editor::Content>,
    previews_requested: HashSet<(MessageId, usize)>,
    /// Last pointer position over a rendered page, for link clicks.
    hover: Option<(MessageId, cosmic::iced::Point)>,
    /// The page whose link the pointer is on: the cursor is a hand there.
    on_link: Option<MessageId>,
    /// A link lookup for the cursor is on its way, and the pointer moved
    /// since it was asked.
    link_probe: (bool, bool),
    /// Where the left button went down on a message body: a click opens a
    /// link, a drag selects text.
    press: Option<(MessageId, cosmic::iced::Point)>,
    /// Text selected (or being selected) in a rendered message.
    page_select: Option<PageSelect>,
    /// The open conversation's subject as selectable text, while selecting.
    subject_select: Option<(String, cosmic::iced::widget::text_editor::Content)>,
    /// Where the left button went down on the subject, and the pointer.
    subject_press: Option<(String, cosmic::iced::Point)>,
    subject_hover: cosmic::iced::Point,
    window_width: f32,
    resizing: Option<Splitter>,
    recipients_open: HashSet<MessageId>,
    /// Reader width renders are made for; follows the real width once it
    /// stops changing, so resizing does not re-render at every step.
    render_width: u32,
    width_gen: u64,
    /// A resize is in progress; renders wait until it settles.
    settling: bool,
    my_addresses: Vec<String>,
    /// Real width of the reader pane, measured while drawing.
    reader_measured: std::rc::Rc<std::cell::Cell<f32>>,
    list_filter: ListFilter,
    show_filters: bool,
    server_searching: bool,
    /// Bumped on each composer edit; autosave waits for a quiet moment.
    compose_gen: u64,
    /// The keyring lookup under way for the composer, if any.
    key_check_pending: Option<composer::KeyCheck>,
    /// Signature editor in settings, and which account it is for.
    confirm_unsubscribe: Option<MessageId>,
    signature_editor: cosmic::iced::widget::text_editor::Content,
    signature_account: usize,
    account_labels: Vec<String>,
    email_theme_labels: Vec<String>,
    /// Downloaded sender logos, and domains already asked for.
    logos: message_list::Logos,
    logos_requested: HashSet<String>,
    /// Open message tabs (head message, subject); the active one is
    /// `selected`.
    tabs: Vec<(MessageId, String)>,
    /// A message was opened in a new tab: the tab bar stays until the
    /// last tab is closed, even with one left.
    tabs_shown: bool,
    /// The reader's "Move to" folder list is open.
    move_menu: bool,
    /// The open conversation shows every collapsed message.
    show_all_messages: bool,
    pending: Vec<Pending>,
    pending_gen: u64,
    /// Sent messages in their undo window, or being sent.
    outbox: Vec<Outgoing>,
    /// Quit once the outbox is empty (Ctrl+Q while a message was waiting).
    quit_when_sent: bool,
    /// Conversations picked with Ctrl/Shift-click.
    picked: HashSet<MessageId>,
    /// Counts list reads: a list arriving from an older one is dropped.
    list_generation: u64,
    /// The list for the open mailbox is being read.
    list_loading: bool,
    pick_anchor: Option<MessageId>,
    modifiers: cosmic::iced::keyboard::Modifiers,
    /// Per account: folder names and ids, for "Move to".
    move_targets: HashMap<AccountId, (Vec<String>, Vec<FolderId>)>,
    /// Session bus connection (libcosmic's), for the launcher badge.
    dbus: Option<zbus::Connection>,
    /// Unread count last shown on the app icon.
    badge: Option<u32>,
    /// The window the composer is shown in, when it has its own.
    composer_window: Option<cosmic::iced::window::Id>,
    /// The open message was put back in the main window: no window for it.
    composer_docked: bool,
    /// The open message was moved to its own window by hand.
    composer_popped: bool,
    /// What is typed in the chat view's reply bar.
    quick_reply: String,
    /// Accounts whose server could not be reached (no network).
    offline: HashSet<AccountId>,
    /// While offline: the wait before the next retry, which grows.
    retry_after: Option<Duration>,
    /// Ignores scheduled retries made stale by a newer one.
    retry_gen: u64,
    /// Older mail being downloaded: folder, cached, total.
    backfill: Option<(String, u32, u32)>,
    /// Messages shown dark (`true`) or light against the email colours
    /// setting.
    dark_override: HashMap<MessageId, bool>,
    /// The settings tab shown (General, Notifications, Mail & privacy,
    /// Accounts).
    settings_tab: settings_page::SettingsTab,
    /// The folders that can notify are listed.
    notify_folders_open: bool,
    /// The About page (libcosmic's about widget) and whether it is shown.
    about: cosmic::widget::about::About,
    /// Messages waiting in the outbox (scheduled, or kept while offline).
    queued: Vec<mail_core::db::Queued>,
    outbox_open: bool,
    /// Signed or encrypted messages: checking, or what was found.
    secure: HashMap<MessageId, Secure>,
    /// Invitations answered this session; `None` while sending.
    invite_answers: HashMap<MessageId, Option<mail_core::calendar::PartStat>>,
    /// The message rendered ahead (see [`App::render_ahead`]), found for
    /// a (selected, next in list) pair.
    ahead: Option<((MessageId, MessageId), Option<Ahead>)>,
    /// Message-IDs already announced, newest last: a Gmail message in the
    /// inbox and a label folder arrives twice.
    notified: VecDeque<String>,
}

impl cosmic::Application for App {
    // Multi-threaded: folder syncs run in parallel.
    type Executor = cosmic::executor::multi::Executor;
    type Flags = Flags;
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, flags: Flags) -> (Self, Task<Message>) {
        let service = MailService::open_default().map_err(|e| e.to_string());
        if let Err(e) = &service {
            tracing::error!("could not open mail database: {e}");
        }
        let mut app = App {
            core,
            service,
            accounts: Vec::new(),
            messages: Vec::new(),
            selected: None,
            conversation: Vec::new(),
            bodies: HashMap::new(),
            expanded: HashSet::new(),
            syncing: HashMap::new(),
            form: None,
            notice: None,
            roles: HashMap::new(),
            confirm_remove: None,
            confirm_delete_folder: None,
            composer: None,
            settings: Settings::load(),
            settings_open: false,
            toasts: widget::toaster::Toasts::new(Message::CloseToast),
            search: String::new(),
            search_gen: 0,
            active: Mailbox::Combined(FolderRole::Inbox),
            folders: HashMap::new(),
            starred: 0,
            collapsed: HashSet::new(),
            folder_filter: String::new(),
            account_menu: None,
            selecting: false,
            show_sidebar: true,
            renderer: mail_render::Renderer::new(),
            pages: HashMap::new(),
            remote_allowed: HashSet::new(),
            simple_view: HashSet::new(),
            fit_width: HashSet::new(),
            show_quoted: HashSet::new(),
            previews: HashMap::new(),
            select_text: HashMap::new(),
            page_select: None,
            previews_requested: HashSet::new(),
            hover: None,
            on_link: None,
            link_probe: (false, false),
            press: None,
            subject_select: None,
            subject_press: None,
            subject_hover: cosmic::iced::Point::ORIGIN,
            window_width: 1280.0,
            resizing: None,
            recipients_open: HashSet::new(),
            render_width: 0,
            width_gen: 0,
            settling: false,
            my_addresses: Vec::new(),
            reader_measured: std::rc::Rc::new(std::cell::Cell::new(0.0)),
            list_filter: ListFilter::All,
            show_filters: false,
            server_searching: false,
            compose_gen: 0,
            key_check_pending: None,
            confirm_unsubscribe: None,
            signature_editor: cosmic::iced::widget::text_editor::Content::new(),
            signature_account: 0,
            account_labels: Vec::new(),
            logos: Default::default(),
            logos_requested: HashSet::new(),
            tabs: Vec::new(),
            tabs_shown: false,
            move_menu: false,
            show_all_messages: false,
            email_theme_labels: vec![
                fl!("email-theme-original"),
                fl!("email-theme-dark"),
                fl!("email-theme-match"),
            ],
            pending: Vec::new(),
            pending_gen: 0,
            outbox: Vec::new(),
            quit_when_sent: false,
            picked: HashSet::new(),
            list_generation: 0,
            list_loading: false,
            pick_anchor: None,
            modifiers: cosmic::iced::keyboard::Modifiers::empty(),
            move_targets: HashMap::new(),
            dbus: None,
            badge: None,
            invite_answers: HashMap::new(),
            secure: HashMap::new(),
            queued: Vec::new(),
            about: cosmic::widget::about::About::default()
                .name(fl!("app-title"))
                .icon(widget::icon::from_svg_bytes(include_bytes!(
                    "../resources/icons/hicolor/scalable/apps/io.github.satyakommula96.Postnova.svg"
                )))
                .version(env!("CARGO_PKG_VERSION"))
                .comments(fl!("about-comments"))
                .license(env!("CARGO_PKG_LICENSE"))
                .license_url("https://www.gnu.org/licenses/gpl-3.0.html")
                .links([
                    (fl!("about-repository"), REPOSITORY.to_owned()),
                    (fl!("about-report-issue"), format!("{REPOSITORY}/issues")),
                    (fl!("about-releases"), format!("{REPOSITORY}/releases")),
                ]),
            settings_tab: settings_page::SettingsTab::default(),
            notify_folders_open: false,
            dark_override: HashMap::new(),
            backfill: None,
            quick_reply: String::new(),
            offline: HashSet::new(),
            retry_after: None,
            retry_gen: 0,
            composer_window: None,
            composer_docked: false,
            composer_popped: false,
            outbox_open: false,
            ahead: None,
            notified: VecDeque::new(),
        };
        app.reload();
        app.reload_outbox();
        tracing::info!(
            accounts = app.accounts.len(),
            hidden = flags.without_window(),
            "app ready"
        );
        let title = match app.core.main_window_id() {
            Some(id) => app.set_window_title(app.window_title(), id),
            None => Task::none(),
        };
        let sync = app.sync_all();
        let full_history = app.settings.full_history;
        let watch = match app.service.clone() {
            Ok(service) => cosmic::task::future(async move {
                service.watch_all();
                service.run_outbox();
                service.set_full_history(full_history);
                Message::Done(Ok(()))
            }),
            Err(_) => Task::none(),
        };
        let mailto = match (&flags.mailto, flags.open) {
            (Some(url), _) => app.compose_mailto(url),
            (None, Some(id)) => app.open_from_outside(id),
            _ if flags.compose => app.compose_new(),
            _ => Task::none(),
        };
        // `--quit` with nothing running: nothing to stop.
        if flags.quit {
            return (app, cosmic::iced::exit());
        }
        let tour = if crate::screenshots::dir().is_some() {
            cosmic::task::future(async {
                tokio::time::sleep(crate::screenshots::START).await;
                Message::Tour(0)
            })
        } else {
            Task::none()
        };
        (app, Task::batch([title, sync, watch, mailto, tour]))
    }

    /// The header menu: new message, refresh, settings, shortcuts, about,
    /// quit.
    fn header_start(&self) -> Vec<Element<'_, Message>> {
        use cosmic::widget::menu;
        let key_binds = HashMap::new();
        // A hamburger button, like other COSMIC apps' main menus.
        let root = widget::button::custom(icon::from_name("open-menu-symbolic").size(16))
            .padding([4, 8])
            .class(cosmic::theme::Button::MenuRoot);
        let bar = menu::bar(vec![menu::Tree::with_children(
            Element::from(root),
            menu::items(
                &key_binds,
                vec![
                    menu::Item::Button(fl!("new-message"), None, MenuAction::NewMessage),
                    menu::Item::Button(fl!("refresh"), None, MenuAction::Refresh),
                    menu::Item::Divider,
                    // Keyboard shortcuts and About are tabs in Settings.
                    menu::Item::Button(fl!("settings"), None, MenuAction::Settings),
                    menu::Item::Divider,
                    menu::Item::Button(fl!("quit"), None, MenuAction::Quit),
                ],
            ),
        )])
        // Wide enough for every entry ("Check for new mail") untruncated.
        .item_width(menu::ItemWidth::Uniform(240));
        vec![bar.into()]
    }

    /// Search, in the middle of the header bar.
    fn header_center(&self) -> Vec<Element<'_, Message>> {
        if self.accounts.is_empty() {
            return Vec::new();
        }
        let mut search = widget::text_input::search_input(fl!("search-placeholder"), &self.search)
            .id(search_id())
            .on_input(Message::Search)
            .width(Length::Fixed(420.0));
        if !self.search.is_empty() {
            search = search.on_clear(Message::Search(String::new()));
        }
        vec![search.into()]
    }

    fn dialog(&self) -> Option<Element<'_, Message>> {
        if let Some(id) = self.confirm_unsubscribe {
            let sender = self
                .conversation
                .iter()
                .find(|m| m.id == id)
                .map(|m| m.from.display().to_owned())
                .unwrap_or_default();
            return Some(
                widget::dialog()
                    .title(fl!("unsubscribe-title", sender = sender))
                    .body(fl!("unsubscribe-body"))
                    .primary_action(
                        widget::button::destructive(fl!("unsubscribe"))
                            .on_press(Message::Unsubscribe(id)),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
                    )
                    .into(),
            );
        }
        if let Some(id) = self.confirm_delete_folder
            && let Some(folder) = self.folders.values().flatten().find(|f| f.id == id)
        {
            let gmail = self
                .accounts
                .iter()
                .find(|a| a.id == folder.account_id)
                .is_some_and(|a| a.config.imap.host.to_ascii_lowercase().contains("gmail"));
            let body = if gmail {
                fl!("delete-label-body")
            } else {
                fl!("delete-folder-body")
            };
            return Some(
                widget::dialog()
                    .title(fl!(
                        "delete-folder-title",
                        name = sidebar::folder_label(folder)
                    ))
                    .body(body)
                    .primary_action(
                        widget::button::destructive(fl!("delete"))
                            .on_press(Message::DeleteFolder(id)),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
                    )
                    .into(),
            );
        }
        let Some(id) = self.confirm_remove else {
            return self.settings_dialog();
        };
        let email = self
            .accounts
            .iter()
            .find(|a| a.id == id)?
            .config
            .email
            .as_str();
        Some(
            widget::dialog()
                .title(fl!("remove-account-title"))
                .body(fl!("remove-account-body", email = email))
                .primary_action(
                    widget::button::destructive(fl!("remove")).on_press(Message::RemoveAccount(id)),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
                )
                .into(),
        )
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            cosmic::iced::time::every(SYNC_INTERVAL).map(|_| Message::Refresh),
            cosmic::iced::event::listen_with(|event, _, id| match event {
                cosmic::iced::Event::Window(cosmic::iced::window::Event::Resized(size)) => {
                    Some(Message::WindowResized(id, size.width))
                }
                cosmic::iced::Event::Window(cosmic::iced::window::Event::Opened {
                    size, ..
                }) => Some(Message::WindowResized(id, size.width)),
                _ => None,
            }),
            // Windows do not close by themselves (see main.rs): close them
            // here, then WindowClosed decides whether the app keeps running.
            cosmic::iced::event::listen_with(|event, _, id| match event {
                cosmic::iced::Event::Window(cosmic::iced::window::Event::CloseRequested) => {
                    Some(Message::CloseRequested(id))
                }
                _ => None,
            }),
        ];
        subs.push(cosmic::iced::event::listen_with(
            |event, status, _| match event {
                // Backspace also when a text input took it: in an empty
                // recipient input it removes the last recipient.
                cosmic::iced::Event::Keyboard(cosmic::iced::keyboard::Event::KeyPressed {
                    key:
                        cosmic::iced::keyboard::Key::Named(
                            cosmic::iced::keyboard::key::Named::Backspace,
                        ),
                    ..
                }) => Some(Message::Composer(composer::Msg::Backspace)),
                cosmic::iced::Event::Keyboard(cosmic::iced::keyboard::Event::KeyPressed {
                    key,
                    modifiers,
                    ..
                }) => shortcut_for(
                    &key,
                    modifiers,
                    status == cosmic::iced::event::Status::Captured,
                )
                .map(Message::Shortcut),
                cosmic::iced::Event::Keyboard(cosmic::iced::keyboard::Event::ModifiersChanged(
                    modifiers,
                )) => Some(Message::ModifiersChanged(modifiers)),

                _ => None,
            },
        ));
        if self.resizing.is_some() {
            subs.push(cosmic::iced::event::listen_with(
                |event, _, _| match event {
                    cosmic::iced::Event::Mouse(cosmic::iced::mouse::Event::CursorMoved {
                        position,
                    }) => Some(Message::PointerMoved(position.x)),
                    cosmic::iced::Event::Mouse(cosmic::iced::mouse::Event::ButtonReleased(
                        cosmic::iced::mouse::Button::Left,
                    )) => Some(Message::EndResize),
                    _ => None,
                },
            ));
        }
        subs.push(Subscription::run(|| {
            futures::StreamExt::map(crate::resume::wakeups(), |()| Message::Resumed)
        }));
        // The network coming back: sync, reconnect push, send the outbox.
        subs.push(Subscription::run(|| {
            futures::StreamExt::map(crate::resume::network_up(), |()| Message::Resumed)
        }));
        if let Ok(service) = &self.service {
            subs.push(Subscription::run_with(Events(service.clone()), |events| {
                futures::stream::unfold(events.0.subscribe(), |mut rx| async move {
                    loop {
                        match rx.recv().await {
                            Ok(event) => return Some((Message::Core(event), rx)),
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                        }
                    }
                })
            }));
        }
        Subscription::batch(subs)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let started = std::time::Instant::now();
        // Only the kind of message is logged, never what it carries.
        let kind = slow_log_enabled().then(|| message_kind(&message));
        let task = self.update_inner(message);
        let handled = started.elapsed();
        // Render (or re-render) open HTML messages whose inputs changed.
        let render = self.render_missing();
        let previews = self.load_previews();
        let logos = self.load_logos();
        let badge = self.update_badge();
        let composer = self.sync_composer_window();
        let unlock = self.unlock_missing();
        let total = started.elapsed();
        if let Some(kind) = kind
            && total > SLOW_UI
        {
            tracing::warn!(
                message = kind,
                handled_ms = handled.as_millis() as u64,
                total_ms = total.as_millis() as u64,
                "slow update: the window could not respond meanwhile"
            );
        }
        Task::batch([task, render, previews, logos, badge, composer, unlock])
    }

    fn view_window(&self, id: cosmic::iced::window::Id) -> Element<'_, Message> {
        match &self.composer {
            Some(composer) if self.composer_window == Some(id) => {
                widget::container(composer.view().map(Message::Composer))
                    .class(cosmic::theme::Container::Background)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
            // A window closing after its message was sent or discarded.
            _ => widget::space::horizontal().into(),
        }
    }

    fn on_close_requested(&self, id: cosmic::iced::window::Id) -> Option<Message> {
        Some(Message::WindowClosed(id))
    }

    fn dbus_connection(&mut self, connection: zbus::Connection) -> Task<Message> {
        self.dbus = Some(connection);
        self.badge = None;
        self.update_badge()
    }

    fn dbus_activation(&mut self, message: cosmic::dbus_activation::Message) -> Task<Message> {
        use cosmic::dbus_activation::Details;
        match message.msg {
            // Another hidden start (login) while already running.
            Details::ActivateAction { action, .. } if action == HIDDEN_ACTION => Task::none(),
            Details::ActivateAction { action, args } if action == COMPOSE_ACTION => {
                match args.first() {
                    Some(url) => self.compose_mailto(url),
                    None => self.compose_new(),
                }
            }
            // `Args` are strings: the id is sent as one (see `Flags::args`).
            Details::ActivateAction { action, args } if action == OPEN_ACTION => {
                match args.first().and_then(|id| id.parse().ok()) {
                    Some(id) => self.open_from_outside(id),
                    None => self.show_window(),
                }
            }
            Details::ActivateAction { action, .. } if action == REFRESH_ACTION => self.sync_all(),
            Details::ActivateAction { action, .. } if action == QUIT_ACTION => self.quit(),
            Details::Open { url } => {
                match url
                    .iter()
                    .find(|u| u.scheme().eq_ignore_ascii_case("mailto"))
                {
                    Some(url) => self.compose_mailto(url.as_str()),
                    None => self.show_window(),
                }
            }
            // Launched again: show the window.
            _ => self.show_window(),
        }
    }

    fn context_drawer(&self) -> Option<ContextDrawer<'_, Message>> {
        if !self.core.window.show_context {
            return None;
        }
        // Only the outbox: settings and the account form are dialogs.
        if self.outbox_open {
            return Some(
                context_drawer::context_drawer(self.outbox_view(), Message::CloseDrawer)
                    .title(fl!("outbox")),
            );
        }
        None
    }

    fn view(&self) -> Element<'_, Message> {
        let started = std::time::Instant::now();
        let view = self.main_view();
        let took = started.elapsed();
        if took > SLOW_UI && slow_log_enabled() {
            tracing::warn!(
                ms = took.as_millis() as u64,
                "slow view: building the window took long"
            );
        }
        view
    }

    fn on_escape(&mut self) -> Task<Message> {
        if self.form.is_some() {
            // Settings (if it was open) shows again.
            self.form = None;
        } else if self.settings_open {
            self.settings_open = false;
        } else if self.move_menu {
            self.move_menu = false;
        } else if self.core.window.show_context {
            self.outbox_open = false;
            self.core.window.show_context = false;
        } else if self.composer.as_ref().is_some_and(Composer::is_blank) {
            self.composer = None;
        } else {
            self.selected = None;
            self.clear_reader();
        }
        Task::none()
    }
}

/// Hashable handle so the event subscription is created once.
struct Events(MailService);

impl Hash for Events {
    fn hash<H: Hasher>(&self, state: &mut H) {
        "mail-core-events".hash(state);
    }
}

impl App {
    /// One sync of the account ended, however it went.
    fn sync_ended(&mut self, id: AccountId) {
        if let Some(count) = self.syncing.get_mut(&id) {
            *count -= 1;
            if *count == 0 {
                self.syncing.remove(&id);
            }
        }
    }

    fn update_inner(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Core(event) => {
                tracing::debug!(?event, "core event");
                match event {
                    Event::SyncStarted(id) => {
                        *self.syncing.entry(id).or_default() += 1;
                    }
                    Event::SyncStopped(id) => {
                        self.sync_ended(id);
                    }
                    Event::SyncFinished(id) => {
                        self.sync_ended(id);
                        // Back online: the offline bar goes, retries stop.
                        if self.offline.remove(&id) && self.offline.is_empty() {
                            self.retry_after = None;
                            self.retry_gen += 1;
                        }
                    }
                    Event::SyncOffline(id) => {
                        self.sync_ended(id);
                        self.offline.insert(id);
                        return self.retry_later();
                    }
                    Event::SyncFailed(id, error) => {
                        self.sync_ended(id);
                        // The server answered, so not offline: the error is
                        // shown instead of a bar promising retries.
                        if self.offline.remove(&id) && self.offline.is_empty() {
                            self.retry_after = None;
                            self.retry_gen += 1;
                        }
                        let name = self
                            .accounts
                            .iter()
                            .find(|a| a.id == id)
                            .map(|a| a.config.email.clone());
                        self.notice = Some(format!("{}: {error}", name.unwrap_or_default()));
                    }
                    Event::OutboxChanged => self.reload_outbox(),
                    Event::Backfill(_, folder, have, total) => {
                        self.backfill = (have < total).then_some((folder, have, total));
                    }
                    Event::OutboxSent(account, subject) => {
                        self.reload_outbox();
                        let toast = self
                            .toasts
                            .push(widget::toaster::Toast::new(fl!(
                                "scheduled-sent",
                                subject = subject
                            )))
                            .map(cosmic::Action::App);
                        let sync = cosmic::Application::update(self, Message::SyncAccount(account));
                        return Task::batch([toast, sync]);
                    }
                    Event::MailboxChanged(_) => {
                        self.reload();
                        return self.load_missing_bodies();
                    }
                    Event::NewMail(account, messages) => {
                        self.reload();
                        let messages = self.worth_announcing(messages);
                        if messages.is_empty() {
                            return Task::none();
                        }
                        let Some(account) = self.accounts.iter().find(|a| a.id == account) else {
                            return Task::none();
                        };
                        if self.settings.notification_sound {
                            crate::sound::play_new_mail();
                        }
                        if !self.settings.notifications {
                            return Task::none();
                        }
                        return Task::batch(crate::notifications::new_mail(account, &messages));
                    }
                }
            }
            Message::Refresh => return self.sync_all(),
            Message::Compose(kind) => {
                // A message being written is kept as a draft.
                let save = self.save_replaced_composer();
                self.open_composer(kind);
                return save;
            }
            Message::Composer(composer::Msg::Discard) => {
                // A discarded message's saved draft goes too.
                let Some(composer) = self.composer.take() else {
                    return Task::none();
                };
                if let (Some(_), Some(account), Ok(service)) = (
                    composer.saved_at,
                    composer.account_id(),
                    self.service.clone(),
                ) {
                    let id = composer.draft_id.clone();
                    return cosmic::task::future(async move {
                        Message::Done(
                            service
                                .delete_draft(account, &id)
                                .await
                                .map_err(|e| e.to_string()),
                        )
                    });
                }
            }
            Message::Composer(composer::Msg::SaveDraft) => return self.save_draft(true),
            Message::Composer(composer::Msg::ImportKey) | Message::ImportKey => {
                return cosmic::task::future(async move {
                    Message::ImportKeyData(pick_key_file().await)
                });
            }
            Message::ImportKeyAttachment(id, index) => {
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                let file = service
                    .attachment(id, index)
                    .map(|(name, _, data)| (name, data))
                    .map_err(|e| e.to_string());
                return cosmic::Application::update(self, Message::ImportKeyData(Some(file)));
            }
            Message::ImportKeyData(file) => {
                let Some(file) = file else {
                    return Task::none();
                };
                return cosmic::task::future(async move {
                    let result = match file {
                        Ok((name, data)) => tokio::task::spawn_blocking(move || {
                            let scheme = mail_core::crypto::Scheme::for_key_file(&name, &data);
                            mail_core::crypto::Gpg::default()
                                .import(scheme, &data)
                                .map_err(|e| e.to_string())
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string())),
                        Err(e) => Err(e),
                    };
                    Message::KeyImported(result)
                });
            }
            Message::KeyImported(result) => {
                let text = match &result {
                    Ok(imported) => {
                        tracing::info!(
                            new = imported.new,
                            secret = imported.secret,
                            "key imported"
                        );
                        let addresses = if imported.addresses.is_empty() {
                            "?".to_owned()
                        } else {
                            imported.addresses.join(", ")
                        };
                        if imported.new == 0 && imported.secret == 0 {
                            fl!("key-unchanged", addresses = addresses)
                        } else {
                            fl!(
                                "key-imported",
                                secret = imported.secret.min(1),
                                addresses = addresses
                            )
                        }
                    }
                    Err(e) => {
                        tracing::warn!("key import failed: {e}");
                        fl!("key-import-failed", error = e.clone())
                    }
                };
                // The composer's key note may have changed.
                self.key_check_pending = None;
                if let Some(composer) = &mut self.composer {
                    composer.key_note = None;
                }
                let recheck = self.check_keys();
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(text))
                    .map(cosmic::Action::App);
                return Task::batch([toast, recheck]);
            }
            Message::Composer(composer::Msg::Attach) => {
                return cosmic::task::future(
                    async move { Message::FilesAttached(pick_files().await) },
                );
            }
            Message::FilesAttached(result) => match (result, &mut self.composer) {
                (Ok(files), Some(composer)) => {
                    tracing::debug!(count = files.len(), "files attached");
                    composer.add_attachments(files);
                }
                (Err(e), Some(composer)) => composer.error = Some(e),
                _ => {}
            },
            Message::AutoSave(generation) => {
                if generation == self.compose_gen
                    && self
                        .composer
                        .as_ref()
                        .is_some_and(|c| c.dirty && !c.saving && !c.sending && !c.is_blank())
                {
                    return self.save_draft(false);
                }
            }
            Message::DraftSaved(id, result, manual) => {
                // The composer may have been replaced or sent meanwhile.
                let Some(composer) = self
                    .composer
                    .as_mut()
                    .into_iter()
                    .chain(self.outbox.iter_mut().map(|o| &mut o.composer))
                    .find(|c| c.draft_id == id)
                else {
                    return Task::none();
                };
                composer.saving = false;
                match result {
                    Ok(()) => {
                        composer.saved_at = Some(chrono::Local::now());
                        if manual {
                            return self
                                .toasts
                                .push(widget::toaster::Toast::new(fl!("draft-saved")))
                                .map(cosmic::Action::App);
                        }
                    }
                    Err(e) => {
                        tracing::warn!("saving draft failed: {e}");
                        composer.dirty = true;
                        if manual {
                            composer.error = Some(e);
                        }
                    }
                }
            }
            Message::EditDraft(summary, result) => match result {
                Ok(body) => {
                    let (text, quote) =
                        mail_core::compose::split_saved(&body.text, body.html.as_deref());
                    let draft = mail_core::compose::Draft {
                        to: summary.to.clone(),
                        cc: summary.cc.clone(),
                        bcc: vec![],
                        subject: summary.subject.clone(),
                        body: text,
                        in_reply_to: None,
                        references: vec![],
                        quote,
                    };
                    let id = summary.message_id.clone().unwrap_or_default();
                    self.composer = Some(Composer::from_saved(
                        &self.accounts,
                        summary.account_id,
                        draft,
                        id,
                    ));
                }
                Err(e) => self.notice = Some(e),
            },
            Message::Composer(composer::Msg::Send) => {
                let Some(composer) = &mut self.composer else {
                    return Task::none();
                };
                if let Err(e) = composer.outgoing() {
                    composer.error = Some(e);
                    return Task::none();
                }
                // The composer closes now; the message waits out the undo
                // window before it reaches the server.
                let Some(mut composer) = self.composer.take() else {
                    return Task::none();
                };
                composer.error = None;
                self.pending_gen += 1;
                let generation = self.pending_gen;
                self.outbox.push(Outgoing {
                    generation,
                    composer,
                    sending: false,
                });
                let toast = widget::toaster::Toast::new(fl!("sending-soon"))
                    .duration(widget::toaster::Duration::Custom(UNDO_WINDOW))
                    .action(fl!("undo"), move |_| Message::UndoSend(generation));
                let toast = self.toasts.push(toast).map(cosmic::Action::App);
                let send = cosmic::task::future(async move {
                    tokio::time::sleep(UNDO_WINDOW).await;
                    Message::SendNow(generation)
                });
                return Task::batch([toast, send]);
            }
            Message::SendNow(generation) => return self.send_outgoing(generation),
            Message::Composer(composer::Msg::PopOut) => {
                self.composer_docked = false;
                self.composer_popped = true;
            }
            Message::Composer(composer::Msg::SendAt(at)) => {
                let (Some(composer), Ok(service)) = (&mut self.composer, self.service.clone())
                else {
                    return Task::none();
                };
                let (account, out) = match composer.outgoing() {
                    Ok(o) => o,
                    Err(e) => {
                        composer.error = Some(e);
                        return Task::none();
                    }
                };
                if let Err(e) = service.queue_message(account, &out, at.with_timezone(&chrono::Utc))
                {
                    composer.error = Some(e.to_string());
                    return Task::none();
                }
                self.composer = None;
                self.reload_outbox();
                return self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!(
                        "scheduled-for",
                        when = at.format("%a %b %-d, %H:%M").to_string()
                    )))
                    .map(cosmic::Action::App);
            }
            Message::OpenOutbox => {
                self.reload_outbox();
                self.form = None;
                self.settings_open = false;
                self.outbox_open = true;
                self.core.window.show_context = true;
            }
            Message::OutboxSendNow(id) => {
                if let Ok(service) = &self.service
                    && let Err(e) = service.send_queued_now(id)
                {
                    self.notice = Some(e.to_string());
                }
            }
            Message::OutboxCancel(id) => {
                if let Ok(service) = &self.service
                    && let Err(e) = service.unqueue(id)
                {
                    self.notice = Some(e.to_string());
                }
                self.reload_outbox();
            }
            Message::OutboxEdit(id) => {
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                match service.unqueue(id) {
                    Ok(Some(item)) => {
                        let save = self.save_replaced_composer();
                        self.composer = Some(Composer::from_outgoing(
                            &self.accounts,
                            item.account,
                            item.message,
                        ));
                        self.outbox_open = false;
                        self.core.window.show_context = false;
                        self.reload_outbox();
                        return save;
                    }
                    Ok(None) => self.reload_outbox(),
                    Err(e) => self.notice = Some(e.to_string()),
                }
            }
            Message::UndoSend(generation) => {
                let Some(index) = self
                    .outbox
                    .iter()
                    .position(|o| o.generation == generation && !o.sending)
                else {
                    return Task::none();
                };
                let outgoing = self.outbox.remove(index);
                tracing::debug!("sending undone");
                // A message started meanwhile is kept as a draft.
                let save = self.save_replaced_composer();
                self.composer = Some(outgoing.composer);
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!("send-undone")))
                    .map(cosmic::Action::App);
                return Task::batch([save, toast, self.show_window()]);
            }
            Message::Tour(step) => {
                use crate::screenshots::{SETTLE, TOUR};
                let Some((what, _)) = TOUR.get(step) else {
                    return cosmic::iced::exit();
                };
                let found = self
                    .messages
                    .iter()
                    .find(|m| m.subject.contains(what.subject))
                    .map(|m| m.id);
                let show = match found {
                    Some(id) => {
                        self.composer = None;
                        if what.fit {
                            self.fit_width.insert(id);
                        }
                        cosmic::Application::update(self, Message::Open(id))
                    }
                    None => {
                        tracing::warn!(
                            subject = what.subject,
                            "screenshot tour: message not found"
                        );
                        Task::none()
                    }
                };
                let shot = cosmic::task::future(async move {
                    tokio::time::sleep(SETTLE).await;
                    Message::TourShot(step)
                });
                return Task::batch([show, shot]);
            }
            Message::TourShot(step) => {
                let Some(id) = self.core.main_window_id() else {
                    return cosmic::iced::exit();
                };

                return cosmic::iced::window::screenshot(id)
                    .map(move |shot| cosmic::Action::App(Message::TourSaved(step, shot)));
            }
            Message::TourSaved(step, shot) => {
                if let Some((_, file)) = crate::screenshots::TOUR.get(step) {
                    match crate::screenshots::save(&shot, file) {
                        Ok(path) => tracing::info!(path = %path.display(), "screenshot saved"),
                        Err(e) => tracing::warn!("screenshot not saved: {e}"),
                    }
                }
                return cosmic::Application::update(self, Message::Tour(step + 1));
            }
            Message::KeysChecked(check, note) => {
                if self.key_check_pending.as_ref() == Some(&check) {
                    self.key_check_pending = None;
                }
                // Only the answer for the message as it still stands.
                if let Some(composer) = &mut self.composer
                    && key_check(&self.accounts, composer).as_ref() == Some(&check)
                {
                    composer.key_note = Some(note);
                }
            }
            Message::Composer(msg) => {
                let address_edit = matches!(
                    msg,
                    composer::Msg::To(_) | composer::Msg::Cc(_) | composer::Msg::Bcc(_)
                );
                let mut tasks = Vec::new();
                if let Some(composer) = &mut self.composer {
                    let keys_before = key_check(&self.accounts, composer);
                    composer.update(msg);
                    // Signing or encrypting: look the keys up again when what
                    // they depend on changed (or no answer is shown yet).
                    let keys = key_check(&self.accounts, composer);
                    if keys != keys_before {
                        composer.key_note = None;
                    }
                    if address_edit {
                        // Suggest people as an address is typed.
                        composer.suggestions = match (composer.address_query(), &self.service) {
                            (Some(query), Ok(service)) => {
                                let chosen = composer.chosen_addresses();
                                service
                                    .contacts(&query, 8)
                                    .unwrap_or_default()
                                    .into_iter()
                                    .filter(|a| !chosen.contains(&a.email.to_lowercase()))
                                    .take(6)
                                    .collect()
                            }
                            _ => Vec::new(),
                        };
                    }
                    if composer.dirty {
                        // Save once typing pauses.
                        self.compose_gen += 1;
                        let generation = self.compose_gen;
                        tasks.push(cosmic::task::future(async move {
                            tokio::time::sleep(AUTOSAVE_AFTER).await;
                            Message::AutoSave(generation)
                        }));
                    }
                }
                tasks.push(self.check_keys());
                return Task::batch(tasks);
            }
            Message::Sent(generation, result) => {
                let Some(index) = self.outbox.iter().position(|o| o.generation == generation)
                else {
                    return Task::none();
                };
                let outgoing = self.outbox.remove(index);
                let quit = self.quit_when_sent && self.outbox.is_empty();
                match result {
                    Ok((account, queued)) => {
                        tracing::info!(account, queued, "message sent or queued");
                        if quit {
                            exit_now();
                        }
                        let text = if queued {
                            fl!("sent-when-online")
                        } else {
                            fl!("message-sent")
                        };
                        let toast = self
                            .toasts
                            .push(widget::toaster::Toast::new(text))
                            .map(cosmic::Action::App);
                        // Picks up the copy in Sent so the conversation shows it.
                        return Task::batch([
                            toast,
                            cosmic::Application::update(self, Message::SyncAccount(account)),
                        ]);
                    }
                    Err(e) => {
                        tracing::warn!("sending failed: {e}");
                        // Back to the composer, with the error, to retry.
                        self.quit_when_sent = false;
                        let mut composer = outgoing.composer;
                        composer.sending = false;
                        composer.error = Some(e);
                        let save = self.save_replaced_composer();
                        self.composer = Some(composer);
                        return Task::batch([save, self.show_window()]);
                    }
                }
            }
            Message::CloseToast(id) => self.toasts.remove(id),
            Message::SearchServer => {
                let (Ok(service), query) = (self.service.clone(), self.search.trim().to_owned())
                else {
                    return Task::none();
                };
                if query.is_empty() {
                    return Task::none();
                }
                self.server_searching = true;
                return cosmic::task::future(async move {
                    Message::ServerSearchDone(
                        service
                            .server_search(&query)
                            .await
                            .map_err(|e| e.to_string()),
                    )
                });
            }
            Message::ServerSearchDone(result) => {
                self.server_searching = false;
                self.reload_messages();
                let text = match result {
                    Ok(0) => fl!("server-search-none"),
                    Ok(n) => fl!("server-search-found", count = n),
                    Err(e) => fl!("server-search-failed", error = e),
                };
                return self
                    .toasts
                    .push(widget::toaster::Toast::new(text))
                    .map(cosmic::Action::App);
            }
            Message::SelectMailbox(mailbox) => {
                self.active = mailbox;
                self.search.clear();
                self.selected = None;
                self.composer = None;
                self.clear_reader();
                if self.core.is_condensed() {
                    self.show_sidebar = false;
                }
                return self.load_messages();
            }
            Message::ListLoaded(generation, list) => self.list_loaded(generation, list),
            Message::ToggleAccount(id) => {
                if !self.collapsed.remove(&id) {
                    self.collapsed.insert(id);
                }
            }
            Message::ToggleAccountMenu(id) => {
                self.account_menu = if self.account_menu == Some(id) {
                    None
                } else {
                    Some(id)
                };
            }
            Message::FolderFilter(text) => self.folder_filter = text,
            Message::ToggleSidebar => {
                self.show_sidebar = !self.show_sidebar;
                return self.settle_width_later();
            }
            Message::LoadImages(id) => {
                tracing::info!(message = id, "remote images allowed for this message");
                self.remote_allowed.insert(id);
            }
            Message::OpenAttachment(id, index) => {
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                return cosmic::task::future(async move {
                    let result = async {
                        let (name, _, data) =
                            service.attachment(id, index).map_err(|e| e.to_string())?;
                        // A private folder per message keeps names from clashing.
                        let dir = dirs::cache_dir()
                            .unwrap_or_else(std::env::temp_dir)
                            .join("postnova")
                            .join("attachments")
                            .join(id.to_string());
                        tokio::fs::create_dir_all(&dir)
                            .await
                            .map_err(|e| e.to_string())?;
                        let path = dir.join(&name);
                        tokio::fs::write(&path, &data)
                            .await
                            .map_err(|e| e.to_string())?;
                        open::that_detached(&path).map_err(|e| e.to_string())
                    }
                    .await;
                    Message::Done(result.map_err(|e| fl!("attachment-open-failed", error = e)))
                });
            }
            Message::SaveAttachment(id, index) => {
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                return cosmic::task::future(async move {
                    let result = async {
                        let (name, _, data) =
                            service.attachment(id, index).map_err(|e| e.to_string())?;
                        let response = match cosmic::dialog::file_chooser::save::Dialog::new()
                            .title(fl!("save-as"))
                            .file_name(name)
                            .save_file()
                            .await
                        {
                            Ok(r) => r,
                            Err(cosmic::dialog::file_chooser::Error::Cancelled) => return Ok(None),
                            Err(e) => return Err(e.to_string()),
                        };
                        let Some(path) = response.url().and_then(|u| u.to_file_path().ok()) else {
                            return Ok(None);
                        };
                        tokio::fs::write(&path, &data)
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok(Some(path))
                    }
                    .await;
                    match result {
                        Ok(Some(path)) => {
                            tracing::info!("attachment saved");
                            let _ = path;
                            Message::Done(Ok(()))
                        }
                        Ok(None) => Message::Done(Ok(())),
                        Err(e) => Message::Done(Err(fl!("attachment-save-failed", error = e))),
                    }
                });
            }
            Message::PreviewLoaded(id, index, bytes) => {
                self.previews
                    .insert((id, index), widget::image::Handle::from_bytes(bytes));
            }
            Message::AskUnsubscribe(id) => self.confirm_unsubscribe = Some(id),
            Message::Unsubscribe(id) => {
                self.confirm_unsubscribe = None;
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                return cosmic::task::future(async move {
                    Message::Unsubscribed(service.unsubscribe(id).await.map_err(|e| e.to_string()))
                });
            }
            Message::Unsubscribed(result) => match result {
                Ok(Some(url)) => {
                    // Only a web page: the sender's site finishes it.
                    return cosmic::Application::update(self, Message::OpenLink(url));
                }
                Ok(None) => {
                    return self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!("unsubscribed")))
                        .map(cosmic::Action::App);
                }
                Err(e) => self.notice = Some(fl!("unsubscribe-failed", error = e)),
            },
            Message::ToggleSelectText(id) => {
                if self.select_text.remove(&id).is_none() {
                    self.show_selectable(id);
                }
            }
            Message::SelectTextAction(id, action) => {
                // Read-only: selection, movement and copy, never edits.
                if !action.is_edit()
                    && let Some(editor) = self.select_text.get_mut(&id)
                {
                    editor.perform(action);
                }
            }
            Message::CopyText(id) => {
                if let Some(text) = self.message_text(id) {
                    let toast = self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!("text-copied")))
                        .map(cosmic::Action::App);
                    return Task::batch([cosmic::iced::clipboard::write(text), toast]);
                }
            }
            Message::ToggleQuoted(id) => {
                if !self.show_quoted.remove(&id) {
                    self.show_quoted.insert(id);
                }
                // Rendered again with or without the quoted part.
                self.pages.remove(&id);
            }
            Message::ToggleActualSize(id) => {
                if !self.fit_width.remove(&id) {
                    self.fit_width.insert(id);
                }
            }
            Message::ToggleSimpleView(id) => {
                if !self.simple_view.remove(&id) {
                    self.simple_view.insert(id);
                }
            }
            Message::PageHover(id, point) => {
                self.hover = Some((id, point));
                let css = self.page_css(id, point);
                if let (Some(select), Some((focus, _))) = (&mut self.page_select, css)
                    && select.id == id
                    && select.dragging
                {
                    select.focus = focus;
                    return self.request_selection();
                }
                if let Some((pressed, start)) = self.press
                    && pressed == id
                    && start.distance(point) > DRAG_DISTANCE
                {
                    self.press = None;
                    // A rendered page selects where dragged; the simple
                    // view becomes selectable text.
                    let Some(((anchor, generation), (focus, _))) =
                        self.page_css(id, start).zip(css)
                    else {
                        self.show_selectable(id);
                        return Task::none();
                    };
                    let clear = self.clear_selection();
                    self.page_select = Some(PageSelect {
                        id,
                        generation,
                        anchor,
                        focus,
                        dragging: true,
                        busy: false,
                        stale: false,
                        text: None,
                    });
                    return Task::batch([clear, self.request_selection()]);
                }
                return self.probe_link();
            }
            Message::HoverLink(id, on_link) => {
                self.link_probe.0 = false;
                self.on_link = (on_link && self.hover.is_some_and(|(h, _)| h == id)).then_some(id);
                if std::mem::take(&mut self.link_probe.1) {
                    return self.probe_link();
                }
            }
            Message::PageSelected(id, generation, result) => {
                let mut text = None;
                if let Ok(selection) = result {
                    if let Some(PageState::Ready(page)) = self.pages.get_mut(&id)
                        && page.generation == generation
                    {
                        page.apply_patches(selection.patches);
                    }
                    text = Some(selection.text);
                }
                if let Some(select) = &mut self.page_select
                    && select.id == id
                    && select.generation == generation
                {
                    select.busy = false;
                    if let Some(text) = text {
                        select.text = text;
                    }
                    if select.stale {
                        return self.request_selection();
                    }
                }
            }
            Message::CopySelection => {
                let Some(text) = self.page_select.as_ref().and_then(|s| s.text.clone()) else {
                    return Task::none();
                };
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!("text-copied")))
                    .map(cosmic::Action::App);
                return Task::batch([cosmic::iced::clipboard::write(text), toast]);
            }
            Message::PageClick(id) => {
                self.press = self
                    .hover
                    .filter(|(hovered, _)| *hovered == id)
                    .or(Some((id, cosmic::iced::Point::ORIGIN)));
            }
            Message::PageLeave(id) => {
                if self.on_link == Some(id) {
                    self.on_link = None;
                }
                if self.press.is_some_and(|(pressed, _)| pressed == id) {
                    self.press = None;
                }
                // The button may be let go outside: the selection stays.
                if let Some(select) = &mut self.page_select
                    && select.id == id
                {
                    select.dragging = false;
                }
            }
            Message::SelectText(id) => self.show_selectable(id),
            Message::PageRightClick(id)
                if self
                    .page_select
                    .as_ref()
                    .is_some_and(|s| s.id == id && s.text.is_some()) =>
            {
                return cosmic::Application::update(self, Message::CopySelection);
            }
            Message::PageRightClick(id) => {
                let Some((_, point)) = self.hover.filter(|(h, _)| *h == id) else {
                    self.show_selectable(id);
                    return Task::none();
                };
                let factor = match self.pages.get(&id) {
                    Some(PageState::Ready(page)) => {
                        page.css_width
                            / page.display_width(self.sheet_width(), self.fit_width.contains(&id))
                    }
                    _ => {
                        self.show_selectable(id);
                        return Task::none();
                    }
                };
                let (x, y) = (point.x * factor, point.y * factor);
                let renderer = self.renderer.clone();
                return cosmic::task::future(async move {
                    Message::LinkToCopy(id, renderer.link_at(id as u64, x, y).await)
                });
            }
            Message::LinkToCopy(id, link) => match link {
                Some(link) => {
                    let (text, toast) = match link
                        .strip_prefix("mailto:")
                        .or_else(|| link.strip_prefix("MAILTO:"))
                    {
                        // Just the address: no "?subject=…" or encoding.
                        Some(rest) => {
                            let address = rest.split('?').next().unwrap_or(rest);
                            let address = percent_decode(address);
                            (address, fl!("address-copied"))
                        }
                        None => (link, fl!("link-copied")),
                    };
                    let toast = self
                        .toasts
                        .push(widget::toaster::Toast::new(toast))
                        .map(cosmic::Action::App);
                    return Task::batch([cosmic::iced::clipboard::write(text), toast]);
                }
                None => self.show_selectable(id),
            },
            Message::SubjectHover(point) => {
                self.subject_hover = point;
                if self
                    .subject_press
                    .as_ref()
                    .is_some_and(|(_, start)| start.distance(point) > DRAG_DISTANCE)
                    && let Some((subject, _)) = self.subject_press.take()
                {
                    let content = cosmic::iced::widget::text_editor::Content::with_text(&subject);
                    self.subject_select = Some((subject, content));
                }
            }
            Message::SubjectPress(subject) => {
                self.subject_press = Some((subject, self.subject_hover));
            }
            Message::SubjectLeave => self.subject_press = None,
            Message::SelectSubject(subject) => {
                let content = cosmic::iced::widget::text_editor::Content::with_text(&subject);
                self.subject_select = Some((subject, content));
            }
            Message::SubjectDone => self.subject_select = None,
            Message::SubjectAction(action) => {
                // Read-only: selection, movement and copy, never edits.
                if !action.is_edit()
                    && let Some((_, content)) = &mut self.subject_select
                {
                    content.perform(action);
                }
            }
            Message::PageRelease(id) => {
                // The end of a drag: the text stays selected.
                if let Some(select) = &mut self.page_select
                    && select.id == id
                    && select.dragging
                {
                    select.dragging = false;
                    self.press = None;
                    return Task::none();
                }
                // Only a click (not a drag) on a rendered page opens a link.
                if self.press.take().is_none_or(|(pressed, _)| pressed != id) {
                    return Task::none();
                }
                // A click lets go of selected text.
                let clear = self.clear_selection();
                let Some((hovered, point)) = self.hover.filter(|(h, _)| *h == id) else {
                    return clear;
                };
                // The page may be shown scaled down to fit the pane, or
                // smaller than laid out (painted at a lower scale).
                let Some(((x, y), _)) = self.page_css(hovered, point) else {
                    return clear;
                };
                let renderer = self.renderer.clone();
                let link = cosmic::task::future(async move {
                    match renderer.link_at(id as u64, x, y).await {
                        Some(url) => Message::OpenLink(url),
                        None => Message::Done(Ok(())),
                    }
                });
                return Task::batch([clear, link]);
            }
            Message::PageRendered(id, options, result) => {
                let wanted = matches!(
                    self.pages.get(&id),
                    Some(PageState::Rendering(o)) if *o == options
                );
                if !wanted {
                    // A newer render was requested meanwhile; it will arrive.
                    return Task::none();
                }
                match result {
                    Ok(page) => {
                        // A selection in the previous render is gone.
                        if self.page_select.as_ref().is_some_and(|s| s.id == id) {
                            self.page_select = None;
                        }
                        self.pages
                            .insert(id, PageState::Ready(ReadyPage::new(page)));
                    }
                    // Dropped while the message was off screen: forget the
                    // attempt, so it is rendered again if it comes back.
                    Err(e) if e == mail_render::CANCELLED => {
                        self.pages.remove(&id);
                    }
                    Err(e) => {
                        self.pages.insert(id, PageState::Failed(e));
                    }
                }
            }
            Message::PageStrips(id, generation, result) => {
                let Some(PageState::Ready(page)) = self.pages.get_mut(&id) else {
                    return Task::none();
                };
                // Strips of an earlier render of this message.
                if page.generation != generation {
                    return Task::none();
                }
                page.painting = false;
                match result {
                    Ok(strips) => page.add_strips(strips),
                    // Off screen for now; painting resumes if it comes back.
                    Err(e) if e == mail_render::CANCELLED => {}
                    // The renderer let the page go: render it again.
                    Err(e) if e == mail_render::EVICTED => {
                        self.pages.remove(&id);
                    }
                    // Painting crashed: rendering again would crash again.
                    Err(e) => {
                        tracing::warn!("painting the rest of a page failed: {e}");
                        self.pages.insert(id, PageState::Failed(e));
                    }
                }
            }
            Message::WindowResized(id, width) => {
                // The composer's window does not shape the main layout.
                if self.core.main_window_id() != Some(id) {
                    if self.composer_window == Some(id) {
                        tracing::debug!(width, "composer window shown");
                    }
                    return Task::none();
                }
                self.window_width = width;
                return self.settle_width_later();
            }
            Message::SetComposerWindow(on) => {
                self.settings.composer_window = on;
                self.settings.save();
                // Applies to the next message; an open one stays put.
                self.composer_docked = true;
            }
            Message::SettleWidth(generation) => {
                if generation == self.width_gen && self.resizing.is_none() {
                    self.settling = false;
                    self.render_width = self.reader_width();
                }
            }
            Message::ToggleRecipients(id) => {
                if !self.recipients_open.remove(&id) {
                    self.recipients_open.insert(id);
                }
            }
            Message::StartResize(which) => self.resizing = Some(which),
            Message::PointerMoved(x) => {
                let sidebar = if self.show_sidebar {
                    self.settings.sidebar_width + SPLITTER
                } else {
                    0.0
                };
                match self.resizing {
                    Some(Splitter::Sidebar) => {
                        self.settings.sidebar_width = x.clamp(SIDEBAR_RANGE.0, SIDEBAR_RANGE.1);
                    }
                    Some(Splitter::List) => {
                        let max =
                            (self.window_width - sidebar - SPLITTER - READER_MIN).max(LIST_MIN);
                        self.settings.list_width = (x - sidebar).clamp(LIST_MIN, max);
                    }
                    None => {}
                }
            }
            Message::EndResize => {
                if self.resizing.take().is_some() {
                    self.settings.save();
                    return self.settle_width_later();
                }
            }
            Message::CopyCode(code) => {
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!("code-copied")))
                    .map(cosmic::Action::App);
                return Task::batch([cosmic::iced::clipboard::write(code), toast]);
            }
            Message::ToggleFilters => self.show_filters = !self.show_filters,
            Message::TrustImages(who, domain) => {
                tracing::info!(domain, "remote images trusted for a sender");
                let list = if domain {
                    &mut self.settings.trusted_image_domains
                } else {
                    &mut self.settings.trusted_image_senders
                };
                if !list.contains(&who) {
                    list.push(who);
                }
                self.settings.save();
            }
            Message::ForgetTrustedImages => {
                self.settings.trusted_image_senders.clear();
                self.settings.trusted_image_domains.clear();
                self.settings.save();
            }
            Message::SetFilter(filter) => {
                self.list_filter = filter;
                self.reload_messages();
            }
            Message::SetChatView(on) => {
                self.settings.chat_view = on;
                self.settings.save();
                // The open conversation keeps its loaded bodies; only which
                // messages start expanded changes (chat view: none).
                if self.selected.is_some() {
                    self.expanded = if on {
                        HashSet::new()
                    } else {
                        let mut open: HashSet<MessageId> = self
                            .conversation
                            .iter()
                            .filter(|m| m.unread)
                            .map(|m| m.id)
                            .collect();
                        open.extend(self.conversation.last().map(|m| m.id));
                        open
                    };
                    return self.load_missing_bodies();
                }
            }
            Message::SetCompactList(on) => {
                self.settings.compact_list = on;
                self.settings.save();
            }
            Message::OpenInTab(id) => {
                if !self.tabs.iter().any(|t| t.0 == id) {
                    // Keep the current message in its own tab.
                    if let Some(current) = self.selected
                        && !self.tabs.iter().any(|t| t.0 == current)
                    {
                        let subject = self.tab_subject(current);
                        self.tabs.push((current, subject));
                    }
                    self.tabs.push((id, String::new()));
                }
                self.tabs_shown = true;
                self.picked.clear();
                return cosmic::Application::update(self, Message::Open(id));
            }
            Message::CloseTab(id) => return self.close_tab(id),
            Message::SetSenderLogos(on) => {
                self.settings.sender_logos = on;
                self.settings.save();
            }
            Message::LogoLoaded(domain, pixels) => {
                if let Some(pixels) = pixels {
                    let size = crate::logos::SIZE;
                    self.logos
                        .insert(domain, widget::image::Handle::from_rgba(size, size, pixels));
                }
            }
            Message::SetEmailTheme(i) => {
                self.settings.email_theme = crate::settings::EmailTheme::ALL[i.min(2)];
                self.settings.save();
            }
            Message::Shortcut(shortcut) => return self.run_shortcut(shortcut),
            Message::CloseReader => {
                if let Some(id) = self.selected
                    && self.tabs.len() > 1
                {
                    return self.close_tab(id);
                }
                self.tabs.clear();
                self.tabs_shown = false;
                self.selected = None;
                self.clear_reader();
            }
            Message::Step(delta) => {
                let index = self
                    .selected
                    .and_then(|id| self.messages.iter().position(|m| m.id == id));
                let next = match index {
                    Some(i) => i as i64 + i64::from(delta),
                    None => 0,
                };
                if let Some(m) = usize::try_from(next)
                    .ok()
                    .and_then(|i| self.messages.get(i))
                {
                    return cosmic::Application::update(self, Message::Open(m.id));
                }
            }
            Message::Search(query) => {
                self.search = query;
                self.search_gen += 1;
                let generation = self.search_gen;
                return cosmic::task::future(async move {
                    tokio::time::sleep(SEARCH_DEBOUNCE).await;
                    Message::RunSearch(generation)
                });
            }
            Message::RunSearch(generation) => {
                if generation == self.search_gen {
                    self.selected = None;
                    self.clear_reader();
                    self.reload_messages();
                }
            }
            Message::SignatureAccount(i) => {
                self.signature_account = i;
                self.load_signature_editor();
            }
            Message::SignatureEdit(action) => self.signature_editor.perform(action),
            Message::SaveSignature => {
                let (Some(account), Ok(service)) =
                    (self.accounts.get(self.signature_account), &self.service)
                else {
                    return Task::none();
                };
                let result = service.set_signature(account.id, &self.signature_editor.text());
                if result.is_ok() {
                    self.reload();
                    return self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!("signature-saved")))
                        .map(cosmic::Action::App);
                }
                return Task::done(cosmic::Action::App(Message::Done(
                    result.map_err(|e| e.to_string()),
                )));
            }
            Message::Quit => return self.quit(),
            Message::QuickReplyEdit(text) => self.quick_reply = text,
            Message::RetrySync(generation) => {
                if generation == self.retry_gen && !self.offline.is_empty() {
                    return self.sync_all();
                }
            }
            Message::RetryNow => {
                self.retry_gen += 1;
                // A sync stuck on a dead connection gives way to the new
                // one below (stopped now, before that one starts).
                if let Ok(service) = &self.service {
                    service.restart_syncs();
                }
                let rewatch = match self.service.clone() {
                    Ok(service) => cosmic::task::future(async move {
                        service.rewatch_all();
                        Message::Done(Ok(()))
                    }),
                    Err(_) => Task::none(),
                };
                return Task::batch([rewatch, self.sync_all()]);
            }
            Message::QuickReplySend => {
                let text = self.quick_reply.trim().to_owned();
                let Some(latest) = self.conversation.last().map(|m| m.id) else {
                    return Task::none();
                };
                if text.is_empty() {
                    return Task::none();
                }
                // A reply to everyone, with the signature and quote, sent
                // the usual way (undo window, outbox when offline).
                let save = self.save_replaced_composer();
                self.open_composer(ComposeKind::Reply(latest, ReplyKind::All));
                let Some(composer) = &mut self.composer else {
                    return save;
                };
                composer.begin_with(&text);
                self.quick_reply.clear();
                let send =
                    cosmic::Application::update(self, Message::Composer(composer::Msg::Send));
                return Task::batch([save, send]);
            }
            Message::SetFullHistory(on) => {
                self.settings.full_history = on;
                self.settings.save();
                if let Ok(service) = &self.service {
                    service.set_full_history(on);
                }
                if on {
                    return self.sync_all();
                }
                self.backfill = None;
            }
            Message::ToggleMessageTheme(id) => {
                // First press: the other way from the setting; second: back.
                if self.dark_override.remove(&id).is_none() {
                    let dark = self.settings.email_theme.dark(cosmic::theme::is_dark());
                    self.dark_override.insert(id, !dark);
                }
            }
            Message::SettingsTab(tab) => self.settings_tab = tab,
            Message::ToggleNotifyFolders => self.notify_folders_open = !self.notify_folders_open,
            Message::OpenHelp => {
                let task = cosmic::Application::update(self, Message::OpenSettings);
                self.settings_tab = settings_page::SettingsTab::Shortcuts;
                return task;
            }
            Message::OpenSettings => {
                // From the menu: the settings themselves, not About or
                // the shortcuts last looked at (those open their own tab).
                if matches!(
                    self.settings_tab,
                    settings_page::SettingsTab::About | settings_page::SettingsTab::Shortcuts
                ) {
                    self.settings_tab = settings_page::SettingsTab::General;
                }
                self.load_signature_editor();
                self.outbox_open = false;
                self.form = None;
                self.settings_open = true;
                // A dialog: the side panel (outbox, account form) closes.
                self.core.window.show_context = false;
            }
            Message::CloseRequested(id) => return cosmic::iced::window::close(id),
            Message::WindowClosed(id) => {
                if self.composer_window == Some(id) {
                    // Closing it keeps the message: it goes back to the
                    // main window.
                    self.composer_window = None;
                    self.composer_docked = true;
                    self.composer_popped = false;
                    if let Some(composer) = &mut self.composer {
                        composer.windowed = false;
                    }
                    return match self.core.main_window_id() {
                        Some(main) => cosmic::iced::window::gain_focus(main),
                        None => self.show_window(),
                    };
                }
                if self.core.main_window_id() != Some(id) {
                    return Task::none();
                }
                if !self.settings.run_in_background {
                    // Forgotten first, so a failed send can open a new one.
                    self.forget_window();
                    return self.quit();
                }
                return self.hide_window();
            }
            Message::Resumed => {
                // Connections from before the suspend are likely gone.
                if let Ok(service) = self.service.clone() {
                    service.restart_syncs();
                    let rewatch = cosmic::task::future(async move {
                        service.rewatch_all();
                        Message::Done(Ok(()))
                    });
                    return Task::batch([rewatch, self.sync_all()]);
                }
            }
            Message::RespondInvite(id, status) => {
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                let Some(BodyState::Loaded(body, ..)) = self.bodies.get(&id) else {
                    return Task::none();
                };
                let Some(invite) = &body.invite else {
                    return Task::none();
                };
                let me = self
                    .conversation
                    .iter()
                    .find(|m| m.id == id)
                    .and_then(|m| self.accounts.iter().find(|a| a.id == m.account_id))
                    .map(|a| a.config.name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| fl!("invite-someone"));
                use mail_core::calendar::PartStat;
                let title = invite.summary.clone();
                let (subject, text) = match status {
                    PartStat::Accepted => (
                        fl!("invite-subject-accepted", title = title.clone()),
                        fl!("invite-text-accepted", name = me),
                    ),
                    PartStat::Tentative => (
                        fl!("invite-subject-maybe", title = title.clone()),
                        fl!("invite-text-maybe", name = me),
                    ),
                    _ => (
                        fl!("invite-subject-declined", title = title.clone()),
                        fl!("invite-text-declined", name = me),
                    ),
                };
                self.invite_answers.insert(id, None);
                return cosmic::task::future(async move {
                    let result = service
                        .respond_to_invite(id, status, subject, text)
                        .await
                        .map_err(|e| e.to_string());
                    Message::InviteAnswered(id, status, result)
                });
            }
            Message::InviteAnswered(id, status, result) => match result {
                Ok(()) => {
                    self.invite_answers.insert(id, Some(status));
                    return self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!("invite-answer-sent")))
                        .map(cosmic::Action::App);
                }
                Err(e) => {
                    tracing::warn!("answering an invitation failed: {e}");
                    self.invite_answers.remove(&id);
                    self.notice = Some(e);
                }
            },
            Message::Unlocked(id, result) => match result {
                Ok(opened) => {
                    self.secure.insert(
                        id,
                        Secure::Opened {
                            encrypted: opened.encrypted,
                            signature: opened.signature,
                        },
                    );
                    // Shown from the opened body (kept in memory only).
                    if opened.encrypted && self.bodies.contains_key(&id) {
                        let mut body = opened.body;
                        body.protection = None;
                        self.bodies.insert(id, BodyState::loaded(body));
                        self.pages.remove(&id);
                    }
                }
                Err(e) => {
                    tracing::warn!(message = id, "could not open a protected message: {e}");
                    self.secure.insert(id, Secure::Failed(e));
                }
            },
            Message::Surface(action) => {
                return cosmic::task::message(cosmic::Action::Surface(action));
            }
            Message::CopyAddress(address) => {
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!("address-copied")))
                    .map(cosmic::Action::App);
                return Task::batch([cosmic::iced::clipboard::write(address), toast]);
            }
            Message::ComposeTo(address) => {
                return self.compose_mailto(&format!("mailto:{address}"));
            }
            Message::SetNotifyFolder(folder, on) => {
                self.settings.notify_folders.retain(|f| *f != folder);
                if on {
                    self.settings.notify_folders.push(folder);
                }
                self.settings.save();
            }
            Message::SetRunInBackground(on) => {
                self.settings.run_in_background = on;
                self.settings.save();
                if !on && let Err(e) = crate::background::set_start_at_login(false) {
                    tracing::warn!("could not remove the autostart entry: {e}");
                }
                if !on && crate::background::in_flatpak() {
                    return cosmic::task::future(async {
                        Message::Done(crate::background::request_portal_autostart(false).await)
                    });
                }
            }
            Message::SetStartAtLogin(on) => {
                if let Err(e) = crate::background::set_start_at_login(on) {
                    tracing::warn!("could not change the autostart entry: {e}");
                    self.notice = Some(e.to_string());
                }
                if crate::background::in_flatpak() {
                    return cosmic::task::future(async move {
                        Message::Done(crate::background::request_portal_autostart(on).await)
                    });
                }
            }
            Message::SetNotifications(on) => {
                self.settings.notifications = on;
                self.settings.save();
            }
            Message::SetNotificationSound(on) => {
                self.settings.notification_sound = on;
                self.settings.save();
                if on {
                    crate::sound::play_new_mail();
                }
            }
            Message::Done(result) => {
                if let Err(e) = result {
                    tracing::warn!("action failed: {e}");
                    // Put back anything optimistically removed from the list.
                    self.reload();
                    self.notice = Some(e);
                }
            }
            Message::Open(id) => {
                // Drafts open in the composer.
                let draft = self
                    .messages
                    .iter()
                    .find(|m| {
                        m.id == id && self.roles.get(&m.folder_id) == Some(&FolderRole::Drafts)
                    })
                    .cloned();
                if let (Some(summary), Ok(service)) = (draft, self.service.clone()) {
                    return cosmic::task::future(async move {
                        let body = service.body(summary.id).await.map_err(|e| e.to_string());
                        Message::EditDraft(summary, body)
                    });
                }
                // A message being written in the pane moves to a window of
                // its own (as typed), so the one clicked shows.
                if self.composer.is_some() && self.composer_window.is_none() {
                    self.composer_docked = false;
                    self.composer_popped = true;
                }
                let previous = self.selected.replace(id);
                if previous != Some(id) {
                    self.show_all_messages = false;
                }
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                let before: HashSet<MessageId> = self.conversation.iter().map(|m| m.id).collect();
                self.conversation = service.conversation(id).unwrap_or_default();
                // Rendered pages are kept for this and the previous
                // conversation (going back is instant), not every one seen.
                let now: HashSet<MessageId> = self.conversation.iter().map(|m| m.id).collect();
                self.pages
                    .retain(|m, _| before.contains(m) || now.contains(m) || *m == id);
                if self.conversation.is_empty()
                    && let Some(head) = self.messages.iter().find(|m| m.id == id)
                {
                    self.conversation.push(head.clone());
                }
                self.note_tab(previous, id);
                self.bodies.clear();
                // The newest message and anything unread start expanded.
                self.expanded = self
                    .conversation
                    .iter()
                    .filter(|m| m.unread)
                    .map(|m| m.id)
                    .collect();
                if let Some(last) = self.conversation.last() {
                    self.expanded.insert(last.id);
                }
                // Chat view shows bubbles; full messages only on request.
                if self.settings.chat_view {
                    self.expanded.clear();
                }
                // Expanded messages load one by one; the rest in one batch so
                // collapsed ones get a preview.
                let open: Vec<MessageId> = self.expanded.iter().copied().collect();
                let mut tasks: Vec<Task<Message>> =
                    open.into_iter().map(|m| self.load_body(m)).collect();
                let rest: Vec<MessageId> = self
                    .conversation
                    .iter()
                    .rev()
                    .filter(|m| !self.expanded.contains(&m.id))
                    .take(CONVERSATION_PRELOAD)
                    .map(|m| m.id)
                    .collect();
                if !rest.is_empty() {
                    let service = service.clone();
                    tasks.push(cosmic::task::future(async move {
                        Message::BodiesLoaded(service.load_bodies(&rest).await)
                    }));
                }
                let unread: Vec<MessageId> = self
                    .conversation
                    .iter()
                    .filter(|m| m.unread)
                    .map(|m| m.id)
                    .collect();
                for m in unread {
                    tasks.push(self.set_unread(m, false));
                }
                if let Some(head) = self.messages.iter_mut().find(|m| m.id == id) {
                    head.unread = false;
                }
                return Task::batch(tasks);
            }
            Message::ToggleExpand(id) => {
                if !self.expanded.remove(&id) {
                    self.expanded.insert(id);
                    return self.load_body(id);
                }
            }
            Message::BodiesLoaded(bodies) => {
                for body in bodies {
                    if self.conversation.iter().any(|m| m.id == body.id)
                        && !self.bodies.contains_key(&body.id)
                    {
                        self.bodies.insert(body.id, BodyState::loaded(body));
                    }
                }
            }
            Message::BodyLoaded(id, result) => {
                if self.conversation.iter().any(|m| m.id == id) {
                    self.bodies.insert(
                        id,
                        match result {
                            Ok(body) => BodyState::loaded(body),
                            Err(e) => {
                                tracing::warn!(message = id, "could not load message: {e}");
                                BodyState::Failed(e)
                            }
                        },
                    );
                }
            }
            Message::SetUnread(id, unread) => return self.set_unread(id, unread),
            Message::SetFlagged(id, flagged) => {
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                return cosmic::task::future(async move {
                    Message::Done(
                        service
                            .set_flagged(id, flagged)
                            .await
                            .map_err(|e| e.to_string()),
                    )
                });
            }
            Message::OpenAddAccount => {
                self.form = Some(Form::default());
            }
            Message::EditAccount(id) => {
                if let Some(account) = self.accounts.iter().find(|a| a.id == id) {
                    self.form = Some(Form::for_account(account));
                    self.account_menu = None;
                }
            }
            Message::AccountUpdated(result) => match result {
                Ok(account) => {
                    tracing::info!(account = account.id, "account settings saved");
                    self.form = None;
                    self.reload();
                    return self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!("account-saved")))
                        .map(cosmic::Action::App);
                }
                Err(e) => {
                    tracing::warn!("saving account failed: {e}");
                    if let Some(form) = &mut self.form {
                        form.busy = false;
                        form.error = Some(e);
                    }
                }
            },
            Message::CloseDrawer => {
                // Settings (a dialog) shows again once the account form
                // closes.
                self.form = None;
                self.outbox_open = false;
                self.core.window.show_context = false;
            }
            Message::Form(msg) => {
                let Some(form) = &mut self.form else {
                    return Task::none();
                };
                let email_changed = matches!(msg, add_account::Msg::Email(_));
                form.update(msg);
                if email_changed && form.wants_lookup() {
                    let generation = form.lookup_gen;
                    return cosmic::task::future(async move {
                        tokio::time::sleep(LOOKUP_DEBOUNCE).await;
                        Message::StartLookup(generation)
                    });
                }
            }
            Message::StartLookup(generation) => {
                let Some(form) = &mut self.form else {
                    return Task::none();
                };
                if form.lookup_gen != generation || !form.wants_lookup() {
                    return Task::none();
                }
                form.lookup = add_account::Lookup::Searching;
                let (name, email) = (form.name.clone(), form.email.trim().to_owned());
                return cosmic::task::future(async move {
                    Message::Discovered(
                        generation,
                        mail_core::autoconfig::discover(&name, &email).await,
                    )
                });
            }
            Message::Discovered(generation, found) => {
                if let Some(form) = &mut self.form
                    && form.lookup_gen == generation
                {
                    form.apply(found);
                }
            }
            Message::SubmitAccount => {
                let (Some(form), Ok(service)) = (&mut self.form, self.service.clone()) else {
                    return Task::none();
                };
                match form.config() {
                    Err(e) => form.error = Some(e),
                    Ok(config) if form.editing.is_some() => {
                        form.busy = true;
                        let (id, password, color) = (
                            form.editing.unwrap_or_default(),
                            form.new_password(),
                            form.color,
                        );
                        return cosmic::task::future(async move {
                            Message::AccountUpdated(
                                service
                                    .update_account(id, config, password, color)
                                    .await
                                    .map_err(|e| e.to_string()),
                            )
                        });
                    }
                    Ok(config) if config.auth.is_oauth() => {
                        form.busy = true;
                        return cosmic::task::future(async move {
                            let open = |url: &str| {
                                if let Err(e) = open::that_detached(url) {
                                    tracing::warn!("could not open the browser: {e}");
                                }
                            };
                            Message::AccountAdded(
                                service
                                    .add_oauth_account(config, open)
                                    .await
                                    .map_err(|e| e.to_string()),
                            )
                        });
                    }
                    Ok(config) => {
                        form.busy = true;
                        let password = form.password.clone();
                        return cosmic::task::future(async move {
                            Message::AccountAdded(
                                service
                                    .add_account(config, password)
                                    .await
                                    .map_err(|e| e.to_string()),
                            )
                        });
                    }
                }
            }
            Message::AccountAdded(result) => match result {
                Ok(account) => {
                    self.form = None;
                    self.reload();
                    let Ok(service) = self.service.clone() else {
                        return Task::none();
                    };
                    return cosmic::task::future(async move {
                        Message::Done(
                            service
                                .sync_account(account.id)
                                .await
                                .map(|_| ())
                                .map_err(|e| e.to_string()),
                        )
                    });
                }
                Err(e) => {
                    tracing::warn!("adding account failed: {e}");
                    if let Some(form) = &mut self.form {
                        form.busy = false;
                        form.error = Some(e);
                    }
                }
            },
            Message::DismissNotice => self.notice = None,
            Message::Move(id, dest) => {
                let ids = self.thread_ids(id);
                let next = self.remove_and_advance(id);
                let undo = self.defer(ids, PendingKind::Move(dest), 1);
                return Task::batch([next, undo]);
            }
            Message::Delete(id) => {
                let ids = self.thread_ids(id);
                let next = self.remove_and_advance(id);
                let undo = self.defer(ids, PendingKind::Delete, 1);
                return Task::batch([next, undo]);
            }
            Message::Undo(generation) => {
                if self.pending.iter().any(|p| p.generation == generation) {
                    self.pending.retain(|p| p.generation != generation);
                    tracing::debug!("action undone");
                    self.reload_messages();
                }
            }
            Message::CommitPending(generation) => {
                let Some(index) = self.pending.iter().position(|p| p.generation == generation)
                else {
                    return Task::none();
                };
                let pending = self.pending.remove(index);
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                return cosmic::task::future(async move {
                    let result = match pending.kind {
                        PendingKind::Move(dest) => service.move_messages(&pending.ids, dest).await,
                        PendingKind::Delete => service.delete_messages(&pending.ids).await,
                        PendingKind::MarkRead => service.set_unread_many(&pending.ids, false).await,
                    };
                    Message::Done(result.map_err(|e| e.to_string()))
                });
            }
            Message::ListClick(id) => {
                let modifiers = self.modifiers;
                if modifiers.control() || self.selecting {
                    if !self.picked.remove(&id) {
                        self.picked.insert(id);
                    }
                    self.pick_anchor = Some(id);
                    return Task::none();
                }
                if modifiers.shift() {
                    let anchor = self.pick_anchor.or(self.selected).unwrap_or(id);
                    let pos = |x| self.messages.iter().position(|m| m.id == x);
                    if let (Some(a), Some(b)) = (pos(anchor), pos(id)) {
                        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                        self.picked
                            .extend(self.messages[lo..=hi].iter().map(|m| m.id));
                    }
                    return Task::none();
                }
                self.picked.clear();
                self.pick_anchor = Some(id);
                return cosmic::Application::update(self, Message::Open(id));
            }
            Message::ModifiersChanged(modifiers) => self.modifiers = modifiers,
            Message::ClearPicked => {
                self.picked.clear();
                self.selecting = false;
            }
            Message::ToggleSelecting => {
                self.selecting = !self.selecting;
                if !self.selecting {
                    self.picked.clear();
                }
            }
            Message::PickAll => self.picked = self.messages.iter().map(|m| m.id).collect(),
            Message::BulkMove(dest) => {
                self.selecting = false;
                let heads: Vec<MessageId> = self.picked.drain().collect();
                let ids: Vec<MessageId> = heads
                    .iter()
                    .flat_map(|h| self.folder_thread_ids(*h))
                    .collect();
                self.messages.retain(|m| !heads.contains(&m.id));
                if self.selected.is_some_and(|s| heads.contains(&s)) {
                    self.selected = None;
                    self.clear_reader();
                }
                let kind = match dest {
                    Some(dest) => PendingKind::Move(dest),
                    None => PendingKind::Delete,
                };
                return self.defer(ids, kind, heads.len());
            }
            Message::BulkRead(unread) => {
                self.selecting = false;
                let heads: Vec<MessageId> = self.picked.drain().collect();
                let ids: Vec<MessageId> = heads
                    .iter()
                    .flat_map(|h| self.folder_thread_ids(*h))
                    .collect();
                for m in self.messages.iter_mut().filter(|m| heads.contains(&m.id)) {
                    m.unread = unread;
                }
                return self.set_unread_many(ids, unread);
            }
            Message::MarkAllRead => {
                let heads: Vec<MessageId> = self
                    .messages
                    .iter()
                    .filter(|m| m.unread)
                    .map(|m| m.id)
                    .collect();
                let ids: Vec<MessageId> = heads
                    .iter()
                    .flat_map(|h| self.folder_thread_ids(*h))
                    .collect();
                for m in self.messages.iter_mut() {
                    m.unread = false;
                }
                // Undoable: one click must not lose every unread mark.
                return self.defer(ids, PendingKind::MarkRead, heads.len());
            }
            Message::ToggleMoveMenu => self.move_menu = !self.move_menu,
            Message::ShowAllMessages => self.show_all_messages = true,
            Message::CloseMoveMenu => self.move_menu = false,
            Message::MoveTo(id, folder) => {
                self.move_menu = false;
                return cosmic::Application::update(
                    self,
                    Message::Move(id, Destination::Folder(folder)),
                );
            }
            Message::SyncAccount(id) => {
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                return cosmic::task::future(async move {
                    let _ = service.sync_account(id).await;
                    Message::Done(Ok(()))
                });
            }
            Message::OpenLink(url) => {
                let lower = url.to_ascii_lowercase();
                if lower.starts_with("https://")
                    || lower.starts_with("http://")
                    || lower.starts_with("mailto:")
                {
                    tracing::debug!("opening link in browser");
                    if let Err(e) = open::that_detached(&url) {
                        tracing::warn!("could not open link: {e}");
                    }
                }
            }
            Message::AskRemoveAccount(id) => self.confirm_remove = Some(id),
            Message::AskDeleteFolder(id) => self.confirm_delete_folder = Some(id),
            Message::DeleteFolder(id) => {
                self.confirm_delete_folder = None;
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                let Some(folder) = self.folders.values().flatten().find(|f| f.id == id) else {
                    return Task::none();
                };
                let name = sidebar::folder_label(folder);
                let account = folder.account_id;
                // Leave the folder before it goes away.
                if self.active == Mailbox::Folder(id) {
                    let inbox = self.folders.get(&account).and_then(|folders| {
                        folders
                            .iter()
                            .find(|f| f.role == Some(FolderRole::Inbox))
                            .map(|f| f.id)
                    });
                    self.active =
                        inbox.map_or(Mailbox::Combined(FolderRole::Inbox), Mailbox::Folder);
                    self.selected = None;
                    self.clear_reader();
                    self.reload_messages();
                }
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!(
                        "folder-deleting",
                        name = name.as_str()
                    )))
                    .map(cosmic::Action::App);
                let delete = cosmic::task::future(async move {
                    let result = service.delete_folder(id).await.map_err(|e| e.to_string());
                    Message::FolderDeleted(name, result)
                });
                return Task::batch([toast, delete]);
            }
            Message::FolderDeleted(name, result) => match result {
                Ok(()) => {
                    self.reload();
                    return self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!(
                            "folder-deleted",
                            name = name
                        )))
                        .map(cosmic::Action::App);
                }
                Err(e) => {
                    tracing::warn!(folder = name, "could not delete folder: {e}");
                    self.notice = Some(fl!("folder-delete-failed", name = name, error = e));
                }
            },
            Message::CloseSettings => self.settings_open = false,
            Message::CloseAccountForm => self.form = None,
            Message::CancelDialog => {
                self.confirm_delete_folder = None;
                self.confirm_remove = None;
                self.confirm_unsubscribe = None;
            }
            Message::RemoveAccount(id) => {
                self.confirm_remove = None;
                if let Ok(service) = &self.service {
                    if let Err(e) = service.remove_account(id) {
                        tracing::warn!(account = id, "could not remove account: {e}");
                        self.notice = Some(e.to_string());
                    } else {
                        tracing::info!(account = id, "account removed");
                    }
                }
                self.selected = None;
                self.clear_reader();
                self.reload();
            }
            Message::NotificationReply(account, folder, id) => {
                // Open the message (and the window), then reply to it.
                let open = cosmic::Application::update(
                    self,
                    Message::NotificationClicked(account, folder, Some(id)),
                );
                let reply = cosmic::Application::update(
                    self,
                    Message::Compose(ComposeKind::Reply(id, ReplyKind::Sender)),
                );
                return Task::batch([open, reply]);
            }
            Message::NotificationClicked(account, folder, message) => {
                tracing::debug!(account, folder, ?message, "notification clicked");
                // Show the folder the mail arrived in, then the message.
                self.search.clear();
                let in_inbox = self.roles.get(&folder) == Some(&FolderRole::Inbox);
                self.active = match self.inbox_of(account) {
                    _ if !in_inbox && self.folder_exists(folder) => Mailbox::Folder(folder),
                    Some(inbox) if self.accounts.len() == 1 => Mailbox::Folder(inbox),
                    _ => Mailbox::Combined(FolderRole::Inbox),
                };
                self.reload_messages();
                let focus = match self.core.main_window_id() {
                    Some(id) => cosmic::iced::window::gain_focus(id),
                    None => self.show_window(),
                };
                let open = match message {
                    Some(id) => cosmic::Application::update(self, Message::Open(id)),
                    None => Task::none(),
                };
                return Task::batch([focus, open]);
            }
        }
        Task::none()
    }

    fn active_mailbox(&self) -> Option<Mailbox> {
        Some(self.active)
    }
}

/// A divider that can be dragged to resize the columns on either side.
/// Space around the floating panes (top: the header bar is above).
const PANES_PADDING: [u16; 4] = [0, 8, 8, 8];

/// An icon shipped in the binary, drawn in the text colour: COSMIC's theme
/// has no clear icons for some actions (its mail-status icons are circles).
fn bundled_icon(svg: &'static [u8]) -> widget::icon::Handle {
    let mut handle = widget::icon::from_svg_bytes(svg);
    handle.symbolic = true;
    handle
}

/// A floating pane: a rounded card on the window background.
fn pane<'a>(
    content: impl Into<Element<'a, Message>>,
) -> widget::Container<'a, Message, cosmic::Theme> {
    widget::container(content)
        .height(Length::Fill)
        .class(cosmic::theme::Container::custom(|theme: &cosmic::Theme| {
            let cosmic = theme.cosmic();
            let primary = cosmic.primary(theme.transparent);
            cosmic::iced::widget::container::Style {
                background: Some(cosmic::iced::Color::from(primary.base).into()),
                text_color: Some(primary.on.into()),
                border: cosmic::iced::Border {
                    radius: cosmic.corner_radii.radius_m.into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        }))
}

fn splitter<'a>(which: Splitter, active: Option<Splitter>) -> Element<'a, Message> {
    let dragging = active == Some(which);
    let line = widget::container(
        widget::Space::new()
            .width(Length::Fixed(if dragging { 3.0 } else { 1.0 }))
            .height(Length::Fill),
    )
    .class(cosmic::theme::Container::custom(
        move |theme: &cosmic::Theme| {
            let cosmic = theme.cosmic();
            // The gap between the panes is the handle; the line shows
            // while dragging.
            let color: cosmic::iced::Color = if dragging {
                cosmic.accent.base.into()
            } else {
                cosmic::iced::Color::TRANSPARENT
            };
            cosmic::iced::widget::container::Style {
                background: Some(color.into()),
                ..Default::default()
            }
        },
    ));
    let handle = widget::container(line)
        .width(Length::Fixed(SPLITTER))
        .height(Length::Fill)
        .align_x(Alignment::Center);
    cosmic::iced::widget::mouse_area(handle)
        .interaction(cosmic::iced::mouse::Interaction::ResizingHorizontally)
        .on_press(Message::StartResize(which))
        .into()
}

/// Asks for files with the desktop's file picker and reads them.
async fn pick_files() -> Result<Vec<mail_core::models::OutgoingAttachment>, String> {
    use cosmic::dialog::file_chooser::{self, open::Dialog};
    let response = match Dialog::new().title(fl!("attach-files")).open_files().await {
        Ok(response) => response,
        Err(file_chooser::Error::Cancelled) => return Ok(vec![]),
        Err(e) => return Err(fl!("file-picker-failed", error = e.to_string())),
    };
    let mut files = Vec::new();
    for url in response.urls() {
        let Ok(path) = url.to_file_path() else {
            continue;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "attachment".into());
        let data = tokio::fs::read(&path).await.map_err(|e| {
            fl!(
                "file-read-failed",
                name = name.clone(),
                error = e.to_string()
            )
        })?;
        files.push(mail_core::models::OutgoingAttachment {
            mime_type: mail_core::models::guess_mime(&name).to_owned(),
            name,
            data: std::sync::Arc::new(data),
        });
    }
    Ok(files)
}

/// The search field, so a shortcut can focus it.
fn search_id() -> widget::Id {
    widget::Id::new("message-search")
}

impl App {
    /// Looks the composer's keys up in the background when signing or
    /// encrypting is chosen and no answer is shown or on its way.
    fn check_keys(&mut self) -> Task<Message> {
        let Some(composer) = &self.composer else {
            return Task::none();
        };
        let Some(check) = key_check(&self.accounts, composer) else {
            return Task::none();
        };
        if composer.key_note.is_some() || self.key_check_pending.as_ref() == Some(&check) {
            return Task::none();
        }
        self.key_check_pending = Some(check.clone());
        cosmic::task::future(async move {
            let note = tokio::task::spawn_blocking({
                let check = check.clone();
                move || check.run()
            })
            .await
            .unwrap_or_else(|e| (true, e.to_string()));
            Message::KeysChecked(check, note)
        })
    }
}

/// Asks for a key file; `None` when cancelled.
async fn pick_key_file() -> Option<Result<(String, Vec<u8>), String>> {
    use cosmic::dialog::file_chooser::{self, open::Dialog};
    let response = match Dialog::new()
        .title(fl!("import-key-title"))
        .open_file()
        .await
    {
        Ok(response) => response,
        Err(file_chooser::Error::Cancelled) => return None,
        Err(e) => return Some(Err(fl!("file-picker-failed", error = e.to_string()))),
    };
    let path = response.url().to_file_path().ok()?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(
        tokio::fs::read(&path)
            .await
            .map(|data| (name.clone(), data))
            .map_err(|e| fl!("file-read-failed", name = name, error = e.to_string())),
    )
}

/// The keyring lookup the composer's signing/encryption choice needs.
fn key_check(accounts: &[Account], composer: &composer::Composer) -> Option<composer::KeyCheck> {
    let id = composer.account_id()?;
    let me = &accounts.iter().find(|a| a.id == id)?.config.email;
    composer.key_check(me)
}

#[cfg(test)]
mod tests {
    #[test]
    fn command_line_flags() {
        use cosmic::app::CosmicFlags;
        let parse = |args: &[&str]| super::Flags::from_args(args.iter().map(|a| a.to_string()));
        let open = parse(&["--open", "42"]);
        assert_eq!(open.open, Some(42));
        assert_eq!(open.action(), Some(&"open"));
        assert_eq!(open.args(), ["42"]);
        assert!(!open.without_window());
        let refresh = parse(&["--refresh"]);
        assert!(refresh.without_window());
        assert_eq!(refresh.action(), Some(&"refresh"));
        let compose = parse(&["--compose"]);
        assert_eq!(compose.action(), Some(&"compose"));
        assert!(compose.args().is_empty());
        let mailto = parse(&["MAILTO:a@b.org"]);
        assert_eq!(mailto.args(), ["MAILTO:a@b.org"]);
        assert!(parse(&["--background"]).without_window());
        let quit = parse(&["--quit"]);
        assert!(quit.without_window());
        assert_eq!(quit.action(), Some(&"quit"));
        assert_eq!(parse(&[]).action(), None);
    }

    use super::{Shortcut, shortcut_for};
    use cosmic::iced::keyboard::{Key, Modifiers, key::Named};

    fn ch(c: &str) -> Key {
        Key::Character(c.into())
    }

    #[test]
    fn shortcuts_respect_text_fields() {
        assert_eq!(
            shortcut_for(&ch("r"), Modifiers::empty(), false),
            Some(Shortcut::Reply)
        );
        assert_eq!(
            shortcut_for(&ch("r"), Modifiers::empty(), true),
            None,
            "typing in a field"
        );
        assert_eq!(
            shortcut_for(&Key::Named(Named::Enter), Modifiers::CTRL, true),
            Some(Shortcut::Send)
        );
        assert_eq!(
            shortcut_for(&ch("f"), Modifiers::CTRL, false),
            Some(Shortcut::Search)
        );
        assert_eq!(
            shortcut_for(&ch("f"), Modifiers::empty(), false),
            Some(Shortcut::Forward)
        );
        assert_eq!(shortcut_for(&ch("j"), Modifiers::ALT, false), None);
        assert_eq!(
            shortcut_for(&Key::Named(Named::ArrowDown), Modifiers::empty(), false),
            Some(Shortcut::Next)
        );
    }
}

impl App {
    /// The main window's content (see `view`, which times it).
    fn main_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        if let Err(e) = &self.service {
            return widget::container(widget::text::body(fl!("storage-error", error = e.as_str())))
                .center(Length::Fill)
                .into();
        }

        if self.accounts.is_empty() {
            let welcome = widget::column::with_capacity(3)
                .spacing(spacing.space_s)
                .align_x(Alignment::Center)
                .push(widget::text::title3(fl!("welcome")))
                .push(widget::text::body(fl!("welcome-body")))
                .push(
                    widget::button::suggested(fl!("add-account")).on_press(Message::OpenAddAccount),
                );
            return widget::container(welcome).center(Length::Fill).into();
        }

        let show_account = !matches!(self.active, Mailbox::Folder(_)) && self.accounts.len() > 1;
        let toolbar = widget::row::with_capacity(3)
            .spacing(spacing.space_xxs)
            .align_y(Alignment::Center)
            .padding([
                spacing.space_s,
                spacing.space_s,
                spacing.space_xxs,
                spacing.space_s,
            ])
            .push(
                widget::button::icon(icon::from_name(if self.show_sidebar {
                    "navbar-open-symbolic"
                } else {
                    "navbar-closed-symbolic"
                }))
                .tooltip(if self.show_sidebar {
                    fl!("hide-sidebar")
                } else {
                    fl!("show-sidebar")
                })
                .on_press(Message::ToggleSidebar),
            )
            .push(self.list_heading())
            .push(
                widget::button::icon(bundled_icon(include_bytes!(
                    "../resources/icons/toolbar/filter-symbolic.svg"
                )))
                .tooltip(fl!("filter"))
                .selected(self.show_filters || self.list_filter != ListFilter::All)
                .on_press(Message::ToggleFilters),
            )
            .push(
                widget::button::icon(bundled_icon(include_bytes!(
                    "../resources/icons/toolbar/select-messages-symbolic.svg"
                )))
                .tooltip(fl!("select-messages"))
                .selected(self.selecting)
                .on_press(Message::ToggleSelecting),
            )
            .push(
                widget::button::icon(bundled_icon(include_bytes!(
                    "../resources/icons/toolbar/mark-all-read-symbolic.svg"
                )))
                .tooltip(fl!("mark-all-read"))
                .on_press_maybe(
                    self.messages
                        .iter()
                        .any(|m| m.unread)
                        .then_some(Message::MarkAllRead),
                ),
            )
            .push(
                widget::button::icon(icon::from_name("view-refresh-symbolic"))
                    .tooltip(if self.syncing.is_empty() {
                        fl!("refresh")
                    } else {
                        fl!("syncing")
                    })
                    .on_press_maybe(self.syncing.is_empty().then_some(Message::Refresh)),
            );
        let mut list = widget::column::with_capacity(5).push(toolbar);
        if let Some((folder, have, total)) = &self.backfill {
            list = list.push(
                widget::container(widget::text::caption(fl!(
                    "full-history-progress",
                    folder = folder.clone(),
                    have = have.to_string(),
                    total = total.to_string()
                )))
                .padding([
                    0,
                    spacing.space_s,
                    spacing.space_xxs,
                    spacing.space_s,
                ]),
            );
        }
        if self.show_filters || self.list_filter != ListFilter::All {
            let chip = |label: String, filter: ListFilter| {
                let button = if self.list_filter == filter {
                    widget::button::suggested(label)
                } else {
                    widget::button::standard(label)
                };
                button.on_press(Message::SetFilter(filter))
            };
            list = list.push(
                widget::row::with_capacity(3)
                    .spacing(spacing.space_xxs)
                    .padding([0, spacing.space_s, spacing.space_xxs, spacing.space_s])
                    .push(chip(fl!("filter-all"), ListFilter::All))
                    .push(chip(fl!("filter-unread"), ListFilter::Unread))
                    .push(chip(fl!("starred"), ListFilter::Starred)),
            );
        }
        if !self.offline.is_empty() {
            list = list.push(self.offline_bar());
        }
        if let Some(notice) = &self.notice {
            list = list.push(
                widget::container(
                    widget::warning(notice.as_str()).on_close(Message::DismissNotice),
                )
                .padding(spacing.space_xs),
            );
        }
        // The open folder's own Gmail label is not repeated on every card.
        let folder_label = match self.active {
            Mailbox::Folder(id) => self
                .folders
                .values()
                .flatten()
                .find(|f| f.id == id)
                .map(|f| f.path.as_str()),
            _ => None,
        };
        let list = list.push(message_list::view(
            &self.messages,
            self.selected,
            &self.picked,
            &self.accounts,
            show_account,
            !self.search.trim().is_empty(),
            message_list::ListStyle {
                compact: self.settings.compact_list,
                width: self.settings.list_width,
                selecting: self.selecting,
                loading: self.list_loading,
                folder_label,
                logos: self.settings.sender_logos.then_some(&self.logos),
                window: self.core.main_window_id(),
            },
        ));
        // While searching: look on the server for mail not downloaded yet.
        let list = if self.search.trim().is_empty() {
            list
        } else {
            list.push(
                widget::container(
                    widget::button::standard(if self.server_searching {
                        fl!("searching-server")
                    } else {
                        fl!("search-server")
                    })
                    .leading_icon(icon::from_name("edit-find-symbolic"))
                    .on_press_maybe((!self.server_searching).then_some(Message::SearchServer)),
                )
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .padding(cosmic::theme::spacing().space_xs),
            )
        };

        // A message opened from a tab may no longer be in the list (another
        // folder or search shows, or a newer reply now heads its thread):
        // its conversation, loaded when it was opened, still has it.
        let selected = self.selected.and_then(|id| {
            self.messages
                .iter()
                .find(|m| m.id == id)
                .or_else(|| self.conversation.iter().find(|m| m.id == id))
                .or_else(|| self.conversation.last())
        });
        let role = selected.and_then(|m| self.roles.get(&m.folder_id).copied());
        // Built inside `responsive` so the pane's real width is known; it is
        // recorded for the next render and used to fit the email.
        let measured = self.reader_measured.clone();
        // The composer stays outside `responsive`, which rebuilds its content
        // on layout and would reset the text fields' focus and cursor.
        let reader: Element<'_, Message> = match &self.composer {
            Some(composer) if self.composer_window.is_none() => {
                composer.view().map(Message::Composer)
            }
            _ if !self.picked.is_empty() => self.bulk_view(),
            _ => cosmic::iced::widget::responsive(move |size| {
                measured.set(size.width);
                let content = reader::view(
                    selected,
                    role,
                    &self.conversation,
                    &self.bodies,
                    &self.expanded,
                    reader::Html {
                        pages: &self.pages,
                        remote_allowed: &self.remote_allowed,
                        simple: &self.simple_view,
                        recipients_open: &self.recipients_open,
                        me: &self.my_addresses,
                        sheet_width: self.sheet_width_for(size.width),
                        fit_width: &self.fit_width,
                        show_quoted: &self.show_quoted,
                        in_thread: self.conversation.len() > 1,
                        previews: &self.previews,
                        select_text: &self.select_text,
                        subject_select: self.subject_select.as_ref(),
                        move_targets: &self.move_targets,
                        logos: self.settings.sender_logos.then_some(&self.logos),
                        move_menu: self.move_menu,
                        show_all: self.show_all_messages,
                        invite_answers: &self.invite_answers,
                        dark_override: &self.dark_override,
                        quick_reply: &self.quick_reply,
                        dark_default: self.settings.email_theme.dark(cosmic::theme::is_dark()),
                        secure: &self.secure,
                        on_link: self.on_link,
                    },
                    self.settings.chat_view,
                );
                widget::container(content)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            })
            .into(),
        };

        let sidebar = || {
            sidebar::view(sidebar::SidebarData {
                accounts: &self.accounts,
                folders: &self.folders,
                starred: self.starred,
                active: self.active,
                collapsed: &self.collapsed,
                filter: &self.folder_filter,
                account_menu: self.account_menu,
                width: self.settings.sidebar_width,
                queued: self.queued.len(),
            })
        };

        if self.core.is_condensed() {
            let page = if self.show_sidebar {
                sidebar()
            } else if selected.is_some() || self.composer.is_some() {
                reader
            } else {
                list.into()
            };
            return widget::toaster::toaster(&self.toasts, page);
        }

        // Open message tabs above the reader.
        let tabs = if self.composer.is_none() && self.picked.is_empty() {
            self.tab_bar()
        } else {
            None
        };
        let reader: Element<'_, Message> = match tabs {
            Some(bar) => widget::column::with_capacity(2)
                .push(bar)
                .push(reader)
                .into(),
            None => reader,
        };
        let mut row = widget::row::with_capacity(5);
        if self.settings.compact_list {
            // Full width: the list, or the open message in its place.
            if self.show_sidebar {
                row = row
                    .push(pane(sidebar()).width(Length::Fixed(self.settings.sidebar_width)))
                    .push(splitter(Splitter::Sidebar, self.resizing));
            }
            let main: Element<'_, Message> = if selected.is_some() || self.composer.is_some() {
                reader
            } else {
                list.into()
            };
            let row = row
                .push(pane(main).width(Length::Fill))
                .padding(PANES_PADDING);
            return widget::toaster::toaster(&self.toasts, row);
        }
        if self.show_sidebar {
            row = row
                .push(pane(sidebar()).width(Length::Fixed(self.settings.sidebar_width)))
                .push(splitter(Splitter::Sidebar, self.resizing));
        }
        let row = row
            .push(pane(list).width(Length::Fixed(self.settings.list_width)))
            .push(splitter(Splitter::List, self.resizing))
            .push(pane(reader).width(Length::Fill))
            .padding(PANES_PADDING);
        widget::toaster::toaster(&self.toasts, row)
    }
}

/// Text selected in a rendered message: from where a drag started to where
/// the pointer went (CSS pixels of render `generation`).
struct PageSelect {
    id: MessageId,
    generation: u64,
    anchor: (f32, f32),
    focus: (f32, f32),
    /// The button is still down.
    dragging: bool,
    /// A selection is with the renderer; `stale` when the pointer moved
    /// since, so the latest is asked for when it is done.
    busy: bool,
    stale: bool,
    text: Option<String>,
}

impl App {
    /// A pointer position over message `id`'s rendered page, in its CSS
    /// pixels, and the render's generation.
    fn page_css(&self, id: MessageId, point: cosmic::iced::Point) -> Option<((f32, f32), u64)> {
        match self.pages.get(&id) {
            Some(PageState::Ready(page)) if !self.simple_view.contains(&id) => {
                let factor = page.css_width
                    / page.display_width(self.sheet_width(), self.fit_width.contains(&id));
                Some(((point.x * factor, point.y * factor), page.generation))
            }
            _ => None,
        }
    }

    /// Asks the renderer whether the pointer is on a link, for the cursor,
    /// unless an answer is on its way (the latest position is asked about
    /// when it arrives).
    fn probe_link(&mut self) -> Task<Message> {
        if self.link_probe.0 {
            self.link_probe.1 = true;
            return Task::none();
        }
        let Some((id, point)) = self.hover else {
            return Task::none();
        };
        let Some(((x, y), _)) = self.page_css(id, point) else {
            self.on_link = None;
            return Task::none();
        };
        self.link_probe.0 = true;
        let renderer = self.renderer.clone();
        cosmic::task::future(async move {
            let on_link = renderer.link_at(id as u64, x, y).await.is_some();
            Message::HoverLink(id, on_link)
        })
    }

    /// Asks the renderer for the current selection, unless one is on its
    /// way (the latest is asked for when it arrives).
    fn request_selection(&mut self) -> Task<Message> {
        let Some(select) = &mut self.page_select else {
            return Task::none();
        };
        if select.busy {
            select.stale = true;
            return Task::none();
        }
        select.busy = true;
        select.stale = false;
        let (id, generation) = (select.id, select.generation);
        let span = (select.anchor, select.focus);
        let renderer = self.renderer.clone();
        cosmic::task::future(async move {
            Message::PageSelected(
                id,
                generation,
                renderer.select(id as u64, generation, Some(span)).await,
            )
        })
    }

    /// Lets go of selected text, painting its highlight away.
    fn clear_selection(&mut self) -> Task<Message> {
        let Some(select) = self.page_select.take() else {
            return Task::none();
        };
        let renderer = self.renderer.clone();
        cosmic::task::future(async move {
            Message::PageSelected(
                select.id,
                select.generation,
                renderer
                    .select(select.id as u64, select.generation, None)
                    .await,
            )
        })
    }
}
