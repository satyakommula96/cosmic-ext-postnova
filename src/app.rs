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

pub const APP_ID: &str = "io.github.satyakommula96.CosmicMail";
const LIST_LIMIT: usize = 500;
const SYNC_INTERVAL: Duration = Duration::from_secs(5 * 60);
const LOOKUP_DEBOUNCE: Duration = Duration::from_millis(700);
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);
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
const REPOSITORY: &str = "https://github.com/satyakommula96/cosmic-mail";

/// The header menu's entries (libcosmic's menu bar, as in the COSMIC app
/// template).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    NewMessage,
    Refresh,
    Settings,
    Shortcuts,
    About,
    Quit,
}

impl cosmic::widget::menu::action::MenuAction for MenuAction {
    type Message = Message;

    fn message(&self) -> Message {
        match self {
            Self::NewMessage => Message::Compose(ComposeKind::New),
            Self::Refresh => Message::Refresh,
            Self::Settings => Message::OpenSettings,
            Self::Shortcuts => Message::Shortcut(Shortcut::Help),
            Self::About => Message::OpenAbout,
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
    SetFullHistory(bool),
    /// Show one message dark or light (or back to the setting).
    ToggleMessageTheme(MessageId),
    /// Show the About page.
    OpenAbout,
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
    RemoveAccount(AccountId),
    CancelDialog,
    OpenLink(String),
    Compose(ComposeKind),
    Composer(composer::Msg),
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
    ToggleAccount(AccountId),
    ToggleAccountMenu(AccountId),
    FolderFilter(String),
    ToggleSidebar,
    /// Open the previous (-1) or next (+1) conversation in the list.
    Step(i32),
    CloseReader,
    Shortcut(Shortcut),
    CloseHelp,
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
    SaveAttachment(MessageId, usize),
    PreviewLoaded(MessageId, usize, Vec<u8>),
    PageHover(MessageId, cosmic::iced::Point),
    PageClick(MessageId),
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
    syncing: HashSet<AccountId>,
    form: Option<Form>,
    notice: Option<String>,
    /// Folder roles, to offer the right actions (e.g. "Not junk").
    roles: HashMap<FolderId, FolderRole>,
    confirm_remove: Option<AccountId>,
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
    /// Replies in a conversation whose quoted history is shown.
    show_quoted: HashSet<MessageId>,
    /// Thumbnails of image attachments, and which have been requested.
    previews: HashMap<(MessageId, usize), widget::image::Handle>,
    /// Messages shown as selectable text.
    select_text: HashMap<MessageId, cosmic::iced::widget::text_editor::Content>,
    previews_requested: HashSet<(MessageId, usize)>,
    /// Last pointer position over a rendered page, for link clicks.
    hover: Option<(MessageId, cosmic::iced::Point)>,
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
    show_help: bool,
    server_searching: bool,
    /// Bumped on each composer edit; autosave waits for a quiet moment.
    compose_gen: u64,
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
    /// Older mail being downloaded: folder, cached, total.
    backfill: Option<(String, u32, u32)>,
    /// Messages shown dark (`true`) or light against the email colours
    /// setting.
    dark_override: HashMap<MessageId, bool>,
    /// The About page (libcosmic's about widget) and whether it is shown.
    about: cosmic::widget::about::About,
    about_open: bool,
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
            syncing: HashSet::new(),
            form: None,
            notice: None,
            roles: HashMap::new(),
            confirm_remove: None,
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
            previews_requested: HashSet::new(),
            hover: None,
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
            show_help: false,
            server_searching: false,
            compose_gen: 0,
            confirm_unsubscribe: None,
            signature_editor: cosmic::iced::widget::text_editor::Content::new(),
            signature_account: 0,
            account_labels: Vec::new(),
            logos: Default::default(),
            logos_requested: HashSet::new(),
            tabs: Vec::new(),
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
                    "../resources/icons/hicolor/scalable/apps/io.github.satyakommula96.CosmicMail.svg"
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
            about_open: false,
            dark_override: HashMap::new(),
            backfill: None,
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
        (app, Task::batch([title, sync, watch, mailto]))
    }

    /// The header menu: new message, refresh, settings, shortcuts, about,
    /// quit.
    fn header_start(&self) -> Vec<Element<'_, Message>> {
        use cosmic::widget::menu;
        let key_binds = HashMap::new();
        let bar = menu::bar(vec![menu::Tree::with_children(
            menu::root(fl!("menu")).apply(Element::from),
            menu::items(
                &key_binds,
                vec![
                    menu::Item::Button(fl!("new-message"), None, MenuAction::NewMessage),
                    menu::Item::Button(fl!("refresh"), None, MenuAction::Refresh),
                    menu::Item::Divider,
                    menu::Item::Button(fl!("settings"), None, MenuAction::Settings),
                    menu::Item::Button(fl!("keyboard-shortcuts"), None, MenuAction::Shortcuts),
                    menu::Item::Button(fl!("about"), None, MenuAction::About),
                    menu::Item::Divider,
                    menu::Item::Button(fl!("quit"), None, MenuAction::Quit),
                ],
            ),
        )]);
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
        if self.show_help {
            let (mut rows, composer) = crate::shortcuts::help_rows();
            rows.extend([
                (
                    "from:  to:  cc:  subject:".to_owned(),
                    fl!("search-help-fields"),
                ),
                (
                    "has:attachment  is:unread  is:starred".to_owned(),
                    fl!("search-help-state"),
                ),
                (
                    "before:2024-05-01  after:  in:folder".to_owned(),
                    fl!("search-help-when"),
                ),
                (
                    "-word  \"exact phrase\"".to_owned(),
                    fl!("search-help-words"),
                ),
                ("Ctrl/Shift+click".to_owned(), fl!("select-all")),
                ("Esc".to_owned(), fl!("close")),
            ]);
            rows.push((String::new(), String::new()));
            rows.push((fl!("shortcut-while-writing"), String::new()));
            rows.extend(composer);
            let mut list = widget::column::with_capacity(rows.len())
                .spacing(cosmic::theme::spacing().space_xxs);
            for (keys, what) in rows {
                list = list.push(
                    widget::row::with_capacity(2)
                        .push(
                            widget::text::body(keys)
                                .font(cosmic::font::mono())
                                .width(Length::Fixed(220.0)),
                        )
                        .push(widget::text::body(what)),
                );
            }
            let list = widget::scrollable(list).height(Length::Fixed(420.0));
            return Some(
                widget::dialog()
                    .title(fl!("keyboard-shortcuts"))
                    .control(list)
                    .primary_action(
                        widget::button::suggested(fl!("close")).on_press(Message::CloseHelp),
                    )
                    .into(),
            );
        }
        let id = self.confirm_remove?;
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
        let task = self.update_inner(message);
        // Render (or re-render) open HTML messages whose inputs changed.
        let render = self.render_missing();
        let previews = self.load_previews();
        let logos = self.load_logos();
        let badge = self.update_badge();
        let composer = self.sync_composer_window();
        let unlock = self.unlock_missing();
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
        if self.about_open && self.form.is_none() {
            return Some(context_drawer::about(
                &self.about,
                |url| Message::OpenLink(url.to_owned()),
                Message::CloseDrawer,
            ));
        }
        if self.outbox_open && self.form.is_none() {
            return Some(
                context_drawer::context_drawer(self.outbox_view(), Message::CloseDrawer)
                    .title(fl!("outbox")),
            );
        }
        if self.settings_open && self.form.is_none() {
            let section = widget::settings::section()
                .title(fl!("notifications"))
                .add(widget::settings::item(
                    fl!("show-notifications"),
                    widget::toggler(self.settings.notifications)
                        .on_toggle(Message::SetNotifications),
                ))
                .add(widget::settings::item(
                    fl!("notification-sound"),
                    widget::toggler(self.settings.notification_sound)
                        .on_toggle(Message::SetNotificationSound),
                ));
            // The user's own folders (Gmail labels); inboxes always notify.
            let several = self.accounts.len() > 1;
            let mut folders = self
                .accounts
                .iter()
                .flat_map(|a| {
                    self.folders
                        .get(&a.id)
                        .into_iter()
                        .flatten()
                        .filter(|f| f.role.is_none())
                        .map(move |f| (a, f))
                })
                .peekable();
            let notify_folders = folders.peek().is_some().then(|| {
                folders.fold(
                    widget::settings::section().title(fl!("notify-folders")),
                    |section, (account, folder)| {
                        let label = sidebar::folder_label(folder);
                        let label = if several {
                            fl!(
                                "notify-folder-in-account",
                                folder = label,
                                account = account.config.email.clone()
                            )
                        } else {
                            label
                        };
                        let id = folder.id;
                        section.add(widget::settings::item(
                            label,
                            widget::toggler(self.settings.notify_folders.contains(&id))
                                .on_toggle_maybe(
                                    self.settings
                                        .notifications
                                        .then_some(move |on| Message::SetNotifyFolder(id, on)),
                                ),
                        ))
                    },
                )
            });
            let background = widget::settings::section()
                .title(fl!("background"))
                .add(widget::settings::item(
                    fl!("run-in-background"),
                    widget::toggler(self.settings.run_in_background)
                        .on_toggle(Message::SetRunInBackground),
                ))
                .add(widget::settings::item(
                    fl!("quit-app"),
                    widget::button::standard(fl!("quit")).on_press(Message::Quit),
                ))
                .add(widget::settings::item(
                    fl!("start-at-login"),
                    // Starting hidden only makes sense when the app runs on.
                    widget::toggler(crate::background::starts_at_login()).on_toggle_maybe(
                        self.settings
                            .run_in_background
                            .then_some(Message::SetStartAtLogin),
                    ),
                ));
            return Some(
                context_drawer::context_drawer(
                    widget::column::with_capacity(6)
                        .spacing(cosmic::theme::spacing().space_m)
                        .push(self.accounts.iter().fold(
                            widget::settings::section().title(fl!("accounts")),
                            |section, account| {
                                section.add(widget::settings::flex_item(
                                    format!("{} — {}", account.title(), account.config.email),
                                    widget::button::standard(fl!("edit"))
                                        .on_press(Message::EditAccount(account.id)),
                                ))
                            },
                        ))
                        .push(section)
                        .push_maybe(notify_folders)
                        .push(background)
                        .push(
                            widget::settings::section()
                                .title(fl!("appearance"))
                                .add(widget::settings::item(
                                    fl!("compact-list"),
                                    widget::toggler(self.settings.compact_list)
                                        .on_toggle(Message::SetCompactList),
                                ))
                                .add(widget::settings::item(
                                    fl!("chat-view"),
                                    widget::toggler(self.settings.chat_view)
                                        .on_toggle(Message::SetChatView),
                                ))
                                .add(widget::settings::item(
                                    fl!("composer-window"),
                                    widget::toggler(self.settings.composer_window)
                                        .on_toggle(Message::SetComposerWindow),
                                ))
                                .add(
                                    widget::settings::item::builder(fl!("full-history"))
                                        .description(fl!("full-history-hint"))
                                        .toggler(
                                            self.settings.full_history,
                                            Message::SetFullHistory,
                                        ),
                                )
                                .add(
                                    widget::settings::item::builder(fl!("sender-logos"))
                                        .description(fl!("sender-logos-hint"))
                                        .toggler(
                                            self.settings.sender_logos,
                                            Message::SetSenderLogos,
                                        ),
                                )
                                .add(widget::settings::item(
                                    fl!("email-theme"),
                                    widget::dropdown(
                                        &self.email_theme_labels,
                                        crate::settings::EmailTheme::ALL
                                            .iter()
                                            .position(|t| *t == self.settings.email_theme),
                                        Message::SetEmailTheme,
                                    ),
                                )),
                        )
                        .push({
                            let mut section = widget::settings::section().title(fl!("signature"));
                            if self.accounts.len() > 1 {
                                section = section.add(widget::settings::item(
                                    fl!("account"),
                                    widget::dropdown(
                                        &self.account_labels,
                                        Some(self.signature_account),
                                        Message::SignatureAccount,
                                    ),
                                ));
                            }
                            section
                                .add(
                                    cosmic::iced::widget::text_editor(&self.signature_editor)
                                        .on_action(Message::SignatureEdit)
                                        .placeholder(fl!("signature-placeholder"))
                                        .height(Length::Fixed(110.0)),
                                )
                                .add(widget::settings::item_row(vec![
                                    widget::space::horizontal().into(),
                                    widget::button::standard(fl!("save"))
                                        .on_press(Message::SaveSignature)
                                        .into(),
                                ]))
                        })
                        .push({
                            let trusted = self.settings.trusted_image_senders.len()
                                + self.settings.trusted_image_domains.len();
                            widget::settings::section().title(fl!("remote-images")).add(
                                widget::settings::flex_item(
                                    fl!("trusted-senders", count = trusted),
                                    widget::button::standard(fl!("forget-all")).on_press_maybe(
                                        (trusted > 0).then_some(Message::ForgetTrustedImages),
                                    ),
                                ),
                            )
                        }),
                    Message::CloseDrawer,
                )
                .title(fl!("settings")),
            );
        }
        let form = self.form.as_ref()?;
        let connect = if form.busy && form.uses_browser() {
            widget::button::suggested(fl!("waiting-for-browser"))
        } else if form.busy {
            widget::button::suggested(fl!("connecting"))
        } else if form.lookup == add_account::Lookup::Searching {
            widget::button::suggested(form.connect_label())
        } else {
            widget::button::suggested(form.connect_label()).on_press(Message::SubmitAccount)
        };
        let footer = widget::row::with_capacity(3)
            .spacing(cosmic::theme::spacing().space_xs)
            .push(widget::space::horizontal())
            .push(widget::button::standard(fl!("cancel")).on_press(Message::CloseDrawer))
            .push(connect);
        Some(
            context_drawer::context_drawer(form.view().map(Message::Form), Message::CloseDrawer)
                .title(if form.editing.is_some() {
                    fl!("edit-account")
                } else {
                    fl!("add-account")
                })
                .footer(footer),
        )
    }

    fn view(&self) -> Element<'_, Message> {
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
                widget::button::icon(icon::from_name("view-filter-symbolic"))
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

        let selected = self
            .selected
            .and_then(|id| self.messages.iter().find(|m| m.id == id));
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
                        move_targets: &self.move_targets,
                        logos: self.settings.sender_logos.then_some(&self.logos),
                        move_menu: self.move_menu,
                        show_all: self.show_all_messages,
                        invite_answers: &self.invite_answers,
                        dark_override: &self.dark_override,
                        dark_default: self.settings.email_theme.dark(cosmic::theme::is_dark()),
                        secure: &self.secure,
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

    fn on_escape(&mut self) -> Task<Message> {
        if self.move_menu {
            self.move_menu = false;
        } else if self.core.window.show_context {
            self.form = None;
            self.settings_open = false;
            self.outbox_open = false;
            self.about_open = false;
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
    fn update_inner(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Core(event) => {
                tracing::debug!(?event, "core event");
                match event {
                    Event::SyncStarted(id) => {
                        self.syncing.insert(id);
                    }
                    Event::SyncFinished(id) => {
                        self.syncing.remove(&id);
                    }
                    Event::SyncFailed(id, error) => {
                        self.syncing.remove(&id);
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
                self.about_open = false;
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
            Message::Composer(msg) => {
                let address_edit = matches!(
                    msg,
                    composer::Msg::To(_) | composer::Msg::Cc(_) | composer::Msg::Bcc(_)
                );
                if let Some(composer) = &mut self.composer {
                    composer.update(msg);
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
                        return cosmic::task::future(async move {
                            tokio::time::sleep(AUTOSAVE_AFTER).await;
                            Message::AutoSave(generation)
                        });
                    }
                }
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
                            return cosmic::iced::exit();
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
                self.reload_messages();
                if self.core.is_condensed() {
                    self.show_sidebar = false;
                }
            }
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
                            .join("cosmic-mail")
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
                if self.select_text.remove(&id).is_none()
                    && let Some(text) = self.message_text(id)
                {
                    self.select_text.insert(
                        id,
                        cosmic::iced::widget::text_editor::Content::with_text(&text),
                    );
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
            Message::PageHover(id, point) => self.hover = Some((id, point)),
            Message::PageClick(id) => {
                let Some((hovered, point)) = self.hover else {
                    return Task::none();
                };
                if hovered != id {
                    return Task::none();
                }
                // The page may be shown scaled down to fit the pane.
                let factor = match self.pages.get(&id) {
                    Some(PageState::Ready(page)) => {
                        page.width
                            / page.display_width(self.sheet_width(), self.fit_width.contains(&id))
                    }
                    _ => 1.0,
                };
                let (x, y) = (point.x * factor, point.y * factor);
                let renderer = self.renderer.clone();
                return cosmic::task::future(async move {
                    match renderer.link_at(id as u64, x, y).await {
                        Some(url) => Message::OpenLink(url),
                        None => Message::Done(Ok(())),
                    }
                });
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
                // Reopen so the right messages start expanded.
                if let Some(id) = self.selected {
                    return cosmic::Application::update(self, Message::Open(id));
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
            Message::CloseHelp => self.show_help = false,
            Message::Shortcut(shortcut) => return self.run_shortcut(shortcut),
            Message::CloseReader => {
                if let Some(id) = self.selected
                    && self.tabs.len() > 1
                {
                    return self.close_tab(id);
                }
                self.tabs.clear();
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
            Message::OpenAbout => {
                self.form = None;
                self.settings_open = false;
                self.outbox_open = false;
                self.about_open = true;
                self.core.window.show_context = true;
            }
            Message::OpenSettings => {
                self.load_signature_editor();
                self.outbox_open = false;
                self.about_open = false;
                self.form = None;
                self.settings_open = true;
                self.core.window.show_context = true;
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
            }
            Message::SetStartAtLogin(on) => {
                if let Err(e) = crate::background::set_start_at_login(on) {
                    tracing::warn!("could not change the autostart entry: {e}");
                    self.notice = Some(e.to_string());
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
                self.core.window.show_context = true;
            }
            Message::EditAccount(id) => {
                if let Some(account) = self.accounts.iter().find(|a| a.id == id) {
                    self.form = Some(Form::for_account(account));
                    self.settings_open = false;
                    self.account_menu = None;
                    self.core.window.show_context = true;
                }
            }
            Message::AccountUpdated(result) => match result {
                Ok(account) => {
                    tracing::info!(account = account.id, "account settings saved");
                    self.form = None;
                    self.core.window.show_context = false;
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
                self.form = None;
                self.settings_open = false;
                self.outbox_open = false;
                self.about_open = false;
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
                    self.core.window.show_context = false;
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
            Message::CancelDialog => {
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

    fn sync_all(&self) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        if self.accounts.is_empty() {
            return Task::none();
        }
        // Per-account failures arrive as SyncFailed events.
        cosmic::task::future(async move {
            let _ = service.sync_all().await;
            Message::Done(Ok(()))
        })
    }

    /// Takes a message out of the list at once (the server catches up in
    /// the background) and opens the one after it.
    /// Records `id` in the tab bar: it replaces the tab that showed
    /// `previous`, or is added; its subject is filled in.
    fn note_tab(&mut self, previous: Option<MessageId>, id: MessageId) {
        let subject = self.tab_subject(id);
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.0 == id) {
            tab.1 = subject;
        } else if let Some(tab) = previous.and_then(|p| self.tabs.iter_mut().find(|t| t.0 == p)) {
            *tab = (id, subject);
        } else {
            self.tabs.push((id, subject));
        }
    }

    fn tab_subject(&self, id: MessageId) -> String {
        self.conversation
            .first()
            .filter(|_| self.selected == Some(id))
            .or_else(|| self.messages.iter().find(|m| m.id == id))
            .map(|m| m.subject.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fl!("no-subject"))
    }

    /// Closes a tab; closing the active one shows its neighbour.
    fn close_tab(&mut self, id: MessageId) -> Task<Message> {
        let Some(index) = self.tabs.iter().position(|t| t.0 == id) else {
            return Task::none();
        };
        self.tabs.remove(index);
        if self.selected != Some(id) {
            return Task::none();
        }
        self.selected = None;
        self.clear_reader();
        let next = self
            .tabs
            .get(index)
            .or_else(|| index.checked_sub(1).and_then(|i| self.tabs.get(i)))
            .map(|t| t.0);
        match next {
            Some(next) => cosmic::Application::update(self, Message::Open(next)),
            None => Task::none(),
        }
    }

    /// Tabs for open messages, shown when there is more than one.
    fn tab_bar(&self) -> Option<Element<'_, Message>> {
        if self.tabs.len() < 2 {
            return None;
        }
        let spacing = cosmic::theme::spacing();
        let tabs = self.tabs.iter().map(|(id, subject)| {
            let active = self.selected == Some(*id);
            let mut title: String = subject.chars().take(28).collect();
            if subject.chars().count() > 28 {
                title.push('…');
            }
            let label = if active {
                widget::text::heading(title)
            } else {
                widget::text::body(title)
            }
            .wrapping(cosmic::iced::widget::text::Wrapping::None);
            let content = widget::row::with_capacity(2)
                .spacing(spacing.space_xxs)
                .align_y(Alignment::Center)
                .push(label)
                .push(
                    widget::button::icon(icon::from_name("window-close-symbolic"))
                        .extra_small()
                        .on_press(Message::CloseTab(*id)),
                );
            widget::button::custom(content)
                .class(cosmic::theme::Button::Text)
                .selected(active)
                .padding([spacing.space_xxxs, spacing.space_xs])
                .on_press(Message::Open(*id))
                .into()
        });
        Some(
            widget::scrollable::horizontal(
                widget::row::with_children(tabs)
                    .spacing(spacing.space_xxs)
                    .padding([spacing.space_xxs, spacing.space_s]),
            )
            .into(),
        )
    }

    fn remove_and_advance(&mut self, id: MessageId) -> Task<Message> {
        self.tabs.retain(|t| t.0 != id);
        let Some(index) = self.messages.iter().position(|m| m.id == id) else {
            return Task::none();
        };
        self.messages.remove(index);
        if self.selected != Some(id) {
            return Task::none();
        }
        self.selected = None;
        self.clear_reader();
        let next = self
            .messages
            .get(index)
            .or_else(|| index.checked_sub(1).and_then(|i| self.messages.get(i)))
            .map(|m| m.id);
        match next {
            Some(next) => cosmic::Application::update(self, Message::Open(next)),
            None => Task::none(),
        }
    }

    /// Saves the composer's draft to the server.
    fn save_draft(&mut self, manual: bool) -> Task<Message> {
        let (Some(composer), Ok(service)) = (&mut self.composer, self.service.clone()) else {
            return Task::none();
        };
        // A draft would put the text on the server unencrypted.
        if composer.encrypt {
            if manual {
                composer.error = Some(fl!("draft-not-saved-encrypted"));
            }
            return Task::none();
        }
        let (account, outgoing) = match composer.draft() {
            Ok(draft) => draft,
            Err(e) => {
                if manual {
                    composer.error = Some(e);
                }
                return Task::none();
            }
        };
        composer.saving = true;
        composer.dirty = false;
        let id = composer.draft_id.clone();
        cosmic::task::future(async move {
            let result = service
                .save_draft(account, &outgoing, &id)
                .await
                .map_err(|e| e.to_string());
            Message::DraftSaved(id, result, manual)
        })
    }

    /// Opens the composer, prefilled for a reply or forward.
    fn open_composer(&mut self, kind: ComposeKind) {
        let original = |id: MessageId| -> Option<(MessageSummary, String, Option<String>)> {
            let m = self
                .conversation
                .iter()
                .chain(&self.messages)
                .find(|m| m.id == id)?
                .clone();
            let (text, html) = match self.bodies.get(&id) {
                Some(BodyState::Loaded(body, ..)) => (body.text.clone(), body.html.clone()),
                _ => self
                    .service
                    .as_ref()
                    .ok()
                    .and_then(|s| s.cached_body(id).ok().flatten())
                    .map(|b| (b.text, b.html))
                    .unwrap_or_else(|| (m.preview.clone(), None)),
            };
            Some((m, text, html))
        };
        // Reply to the newest message of the open conversation.
        let latest = |id: MessageId| {
            if self.selected == Some(id) {
                self.conversation.last().map_or(id, |m| m.id)
            } else {
                id
            }
        };
        let current_account = match self.active {
            Mailbox::Folder(f) => self.account_of_folder(f),
            _ => None,
        };
        let (title, from, draft) = match kind {
            ComposeKind::New => (
                fl!("new-message"),
                current_account,
                mail_core::compose::Draft::default(),
            ),
            ComposeKind::Reply(id, how) => {
                let Some((m, text, html)) = original(latest(id)) else {
                    return;
                };
                let me = self
                    .accounts
                    .iter()
                    .find(|a| a.id == m.account_id)
                    .map(|a| a.config.email.clone())
                    .unwrap_or_default();
                let title = if how == ReplyKind::All {
                    fl!("reply-all")
                } else {
                    fl!("replying")
                };
                (
                    title,
                    Some(m.account_id),
                    mail_core::compose::reply(&m, &text, html.as_deref(), &me, how),
                )
            }
            ComposeKind::Forward(id) => {
                let Some((m, text, html)) = original(latest(id)) else {
                    return;
                };
                (
                    fl!("forwarding"),
                    Some(m.account_id),
                    mail_core::compose::forward(&m, &text, html.as_deref()),
                )
            }
        };
        let mut composer = Composer::new(title, &self.accounts, from, draft);
        // Answering an encrypted message: the answer is encrypted too.
        if let ComposeKind::Reply(id, _) | ComposeKind::Forward(id) = kind {
            let id = latest(id);
            if matches!(
                self.secure.get(&id),
                Some(Secure::Opened {
                    encrypted: true,
                    ..
                })
            ) {
                composer.encrypt = true;
            }
        }
        self.composer = Some(composer);
    }

    /// Width a rendered email can use: the measured reader pane minus the
    /// page padding, the message card padding and the scrollbar.
    fn sheet_width(&self) -> f32 {
        let pane = self.reader_measured.get();
        self.sheet_width_for(if pane > 0.0 {
            pane
        } else {
            self.estimated_reader_width()
        })
    }

    fn sheet_width_for(&self, pane: f32) -> f32 {
        let spacing = cosmic::theme::spacing();
        (pane - f32::from(spacing.space_l) * 2.0 - f32::from(spacing.space_s) * 2.0 - 16.0)
            .max(240.0)
    }

    /// Render width: the sheet width in steps of 16 px.
    fn reader_width(&self) -> u32 {
        ((self.sheet_width() as u32) / 16) * 16
    }

    /// Before the first draw, a guess from the column widths.
    fn estimated_reader_width(&self) -> f32 {
        let mut width = self.window_width;
        if !self.core.is_condensed() {
            if self.show_sidebar {
                width -= self.settings.sidebar_width + SPLITTER;
            }
            if !self.settings.compact_list {
                width -= self.settings.list_width + SPLITTER;
            }
        }
        width
    }

    /// Starts renders for expanded HTML messages that have none for the
    /// current width, scale and image setting.
    /// Runs a keyboard shortcut against the open conversation.
    fn run_shortcut(&mut self, shortcut: Shortcut) -> Task<Message> {
        match shortcut {
            Shortcut::Help => {
                self.show_help = true;
                Task::none()
            }
            Shortcut::Quit => self.quit(),
            Shortcut::Search => cosmic::widget::text_input::focus(search_id()),
            _ => match self.shortcut_message(shortcut) {
                Some(message) => cosmic::Application::update(self, message),
                None => Task::none(),
            },
        }
    }

    fn shortcut_message(&self, shortcut: Shortcut) -> Option<Message> {
        let head = self.selected;
        let summary = || head.and_then(|id| self.messages.iter().find(|m| m.id == id));
        Some(match shortcut {
            Shortcut::Compose => Message::Compose(ComposeKind::New),
            Shortcut::Send => {
                self.composer.as_ref()?;
                Message::Composer(composer::Msg::Send)
            }
            Shortcut::Refresh => Message::Refresh,
            Shortcut::SelectAll => Message::PickAll,
            Shortcut::Next => Message::Step(1),
            Shortcut::Previous => Message::Step(-1),
            Shortcut::Settings => Message::OpenSettings,
            Shortcut::Folder(n) => {
                const ORDER: [FolderRole; 6] = [
                    FolderRole::Inbox,
                    FolderRole::Sent,
                    FolderRole::Archive,
                    FolderRole::Junk,
                    FolderRole::Trash,
                    FolderRole::Drafts,
                ];
                let role = *ORDER.get(usize::from(n).checked_sub(1)?)?;
                Message::SelectMailbox(Mailbox::Combined(role))
            }
            Shortcut::SaveDraft => {
                self.composer.as_ref()?;
                Message::Composer(composer::Msg::SaveDraft)
            }
            Shortcut::Attach => {
                self.composer.as_ref()?;
                Message::Composer(composer::Msg::Attach)
            }
            Shortcut::Discard => {
                self.composer.as_ref()?;
                Message::Composer(composer::Msg::Discard)
            }
            Shortcut::Help | Shortcut::Search | Shortcut::Quit => return None,
            // The rest act on the open conversation, not while writing.
            _ if self.composer.is_some() => return None,
            Shortcut::Reply => Message::Compose(ComposeKind::Reply(head?, ReplyKind::Sender)),
            Shortcut::ReplyAll => Message::Compose(ComposeKind::Reply(head?, ReplyKind::All)),
            Shortcut::Forward => Message::Compose(ComposeKind::Forward(head?)),
            Shortcut::Archive => Message::Move(head?, Destination::Archive),
            Shortcut::Delete => Message::Delete(head?),
            Shortcut::Junk => Message::Move(head?, Destination::Junk),
            Shortcut::MoveToInbox => Message::Move(head?, Destination::Inbox),
            Shortcut::CopySender => Message::CopyAddress(summary()?.from.email.clone()),
            Shortcut::CloseMessage => {
                let id = head?;
                if self.tabs.iter().any(|t| t.0 == id) {
                    Message::CloseTab(id)
                } else {
                    Message::CloseReader
                }
            }
            Shortcut::Star => {
                let m = summary()?;
                Message::SetFlagged(m.id, !m.flagged)
            }
            Shortcut::ToggleRead => {
                let m = summary()?;
                Message::SetUnread(m.id, !m.unread)
            }
        })
    }

    fn load_signature_editor(&mut self) {
        let text = self
            .accounts
            .get(self.signature_account)
            .map(|a| a.config.signature.clone())
            .unwrap_or_default();
        self.signature_editor = cosmic::iced::widget::text_editor::Content::with_text(&text);
    }

    /// A message's plain text (what the simple view shows).
    fn message_text(&self, id: MessageId) -> Option<String> {
        match self.bodies.get(&id) {
            Some(BodyState::Loaded(body, ..)) => Some(body.text.clone()),
            _ => None,
        }
    }

    /// Loads thumbnails for image attachments of open messages.
    /// Starts downloads of sender logos for the listed and open messages,
    /// when logos are turned on. Each domain is asked for once per run.
    fn load_logos(&mut self) -> Task<Message> {
        const PER_PASS: usize = 12;
        if !self.settings.sender_logos {
            return Task::none();
        }
        let mut tasks = Vec::new();
        let senders = self
            .messages
            .iter()
            .take(200)
            .chain(self.conversation.iter())
            .map(|m| m.from.email.as_str());
        for email in senders {
            if tasks.len() >= PER_PASS {
                break;
            }
            let Some(domain) = crate::logos::domain_for(email) else {
                continue;
            };
            if !self.logos_requested.insert(domain.clone()) {
                continue;
            }
            tasks.push(cosmic::task::future(async move {
                let pixels = crate::logos::load(domain.clone()).await;
                Message::LogoLoaded(domain, pixels)
            }));
        }
        Task::batch(tasks)
    }

    fn load_previews(&mut self) -> Task<Message> {
        const MAX_PREVIEW_BYTES: usize = 8 * 1024 * 1024;
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let mut wanted = Vec::new();
        for id in self.conversation.iter().map(|m| m.id) {
            let Some(BodyState::Loaded(body, ..)) = self.bodies.get(&id) else {
                continue;
            };
            for (i, a) in body.attachments.iter().enumerate() {
                let key = (id, i);
                if a.mime_type.starts_with("image/")
                    && a.size <= MAX_PREVIEW_BYTES
                    && self.previews_requested.insert(key)
                {
                    wanted.push(key);
                }
            }
        }
        Task::batch(wanted.into_iter().map(|(id, i)| {
            let service = service.clone();
            cosmic::task::future(async move {
                match service.attachment(id, i) {
                    Ok((_, _, bytes)) => Message::PreviewLoaded(id, i, bytes),
                    Err(e) => Message::Done(Err(e.to_string())),
                }
            })
        }))
    }

    /// Re-measures the reader width once it has been stable for a moment.
    fn settle_width_later(&mut self) -> Task<Message> {
        self.width_gen += 1;
        self.settling = true;
        let generation = self.width_gen;
        cosmic::task::future(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            Message::SettleWidth(generation)
        })
    }

    fn render_missing(&mut self) -> Task<Message> {
        if self.core.main_window_id().is_none() {
            // Nothing is shown while running without a window.
            self.renderer.retain([]);
            return Task::none();
        }
        if self.resizing.is_some() {
            return Task::none();
        }
        // Follow the measured pane: the first renders may have used a guess
        // made before the pane was drawn. While resizing, wait for it to settle.
        if !self.settling {
            self.render_width = self.reader_width();
        }
        let base = mail_render::Options {
            width: self.render_width,
            scale: self.core.scale_factor(),
            allow_remote: false,
            dark: self.settings.email_theme.dark(cosmic::theme::is_dark()),
        };
        let mut tasks = Vec::new();
        let shown: Vec<MessageId> = self
            .expanded
            .iter()
            .copied()
            .filter(|id| !self.simple_view.contains(id))
            .collect();
        let ahead = self.ahead_target();
        // Work queued for messages no longer on screen is dropped.
        self.renderer.retain(
            shown
                .iter()
                .map(|&id| id as u64)
                .chain(ahead.map(|a| a.id as u64)),
        );
        for &id in &shown {
            let Some(BodyState::Loaded(body, ..)) = self.bodies.get(&id) else {
                continue;
            };
            let Some(html) = &body.html else { continue };
            let options = mail_render::Options {
                allow_remote: self.remote_allowed.contains(&id)
                    || self
                        .conversation
                        .iter()
                        .find(|m| m.id == id)
                        .is_some_and(|m| self.settings.trusts_images_from(&m.from.email)),
                // Shown dark or light for this message only, when asked.
                dark: self.dark_override.get(&id).copied().unwrap_or(base.dark),
                ..base
            };
            let current = match self.pages.get_mut(&id) {
                Some(PageState::Rendering(o)) => Some(*o),
                Some(PageState::Ready(p)) => {
                    // The first screen shows; paint the rest of a long page.
                    if p.options == options && p.more && !p.painting {
                        p.painting = true;
                        let generation = p.generation;
                        let renderer = self.renderer.clone();
                        tasks.push(cosmic::task::future(async move {
                            let strips = renderer.paint_more(id as u64, generation).await;
                            Message::PageStrips(id, generation, strips)
                        }));
                    }
                    Some(p.options)
                }
                Some(PageState::Failed(_)) => continue,
                None => None,
            };
            if current == Some(options) {
                continue;
            }
            // In a conversation, replies show without the quoted history
            // (earlier messages are right above) unless asked for.
            let source = match (
                self.conversation.len() > 1 && !self.show_quoted.contains(&id),
                self.bodies.get(&id),
            ) {
                (true, Some(BodyState::Loaded(_, _, Some(_)))) => {
                    mail_core::document::strip_quoted_html(html).unwrap_or_else(|| html.clone())
                }
                _ => html.clone(),
            };
            let html = mail_render::inline_cid_images(&source, &body.inline_images);
            self.pages.insert(id, PageState::Rendering(options));
            let renderer = self.renderer.clone();
            tasks.push(cosmic::task::future(async move {
                let page = renderer.render(id as u64, html, options).await;
                Message::PageRendered(id, options, page)
            }));
        }
        // Once everything on screen is painted, get the next message ready.
        let busy = !tasks.is_empty()
            || shown.iter().any(|id| match self.pages.get(id) {
                Some(PageState::Rendering(_)) => true,
                Some(PageState::Ready(p)) => p.more,
                _ => false,
            });
        if !busy
            && let Some(ahead) = ahead
            && !shown.contains(&ahead.id)
            && !self.pages.contains_key(&ahead.id)
        {
            let options = mail_render::Options {
                allow_remote: ahead.trusted,
                ..base
            };
            tasks.push(self.render_ahead(ahead, options));
        }
        Task::batch(tasks)
    }

    /// The message to render ahead: the newest of the conversation after
    /// the selected one in the list, unless it is a draft. Looked up once
    /// per (selected, next) pair.
    fn ahead_target(&mut self) -> Option<Ahead> {
        if self.settings.chat_view {
            return None;
        }
        let selected = self.selected?;
        let index = self.messages.iter().position(|m| m.id == selected)?;
        let head = self.messages.get(index + 1)?;
        let key = (selected, head.id);
        if let Some((cached, ahead)) = self.ahead
            && cached == key
        {
            return ahead;
        }
        let ahead = if self.roles.get(&head.folder_id) == Some(&FolderRole::Drafts) {
            None
        } else {
            let service = self.service.as_ref().ok()?;
            let conversation = service.conversation(head.id).unwrap_or_default();
            let newest = conversation.last().unwrap_or(head);
            Some(Ahead {
                id: newest.id,
                messages: conversation.len().max(1),
                trusted: self.settings.trusts_images_from(&newest.from.email),
            })
        };
        self.ahead = Some((key, ahead));
        ahead
    }

    /// Renders the first screen of `ahead` from its cached body (nothing is
    /// downloaded), so it shows at once when opened. The page waits in
    /// `pages` under its own id; opening it finds it ready.
    fn render_ahead(&mut self, ahead: Ahead, options: mail_render::Options) -> Task<Message> {
        let body = self
            .service
            .as_ref()
            .ok()
            .and_then(|s| s.cached_body(ahead.id).ok().flatten());
        let Some((html, inline_images)) = body.and_then(|b| Some((b.html?, b.inline_images)))
        else {
            // Plain text or not downloaded: nothing to render ahead. Noted,
            // so the body is not read again on every update.
            if let Some((_, target)) = &mut self.ahead {
                *target = None;
            }
            return Task::none();
        };
        // As the reader would show it (see render_missing).
        let source = if ahead.messages > 1 && !self.show_quoted.contains(&ahead.id) {
            mail_core::document::strip_quoted_html(&html).unwrap_or(html)
        } else {
            html
        };
        let html = mail_render::inline_cid_images(&source, &inline_images);
        let id = ahead.id;
        tracing::debug!(id, "rendering the next message ahead");
        self.pages.insert(id, PageState::Rendering(options));
        let renderer = self.renderer.clone();
        cosmic::task::future(async move {
            let page = renderer.render(id as u64, html, options).await;
            Message::PageRendered(id, options, page)
        })
    }

    /// Hands an outbox message to the server.
    fn send_outgoing(&mut self, generation: u64) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let Some(outgoing) = self
            .outbox
            .iter_mut()
            .find(|o| o.generation == generation && !o.sending)
        else {
            return Task::none();
        };
        let (account, message) = match outgoing.composer.outgoing() {
            Ok(m) => m,
            Err(e) => {
                return cosmic::task::future(async move { Message::Sent(generation, Err(e)) });
            }
        };
        outgoing.sending = true;
        outgoing.composer.sending = true;
        cosmic::task::future(async move {
            // No connection: kept in the outbox and sent when back online.
            let result = service
                .send_or_queue(account, message)
                .await
                .map(|queued| (account, queued));
            Message::Sent(generation, result.map_err(|e| e.to_string()))
        })
    }

    /// Quits, first sending messages still in their undo window.
    fn quit(&mut self) -> Task<Message> {
        // Asked again while sending: quit anyway.
        if self.outbox.is_empty() || self.quit_when_sent {
            return cosmic::iced::exit();
        }
        tracing::info!(waiting = self.outbox.len(), "sending before quitting");
        self.quit_when_sent = true;
        let waiting: Vec<u64> = self
            .outbox
            .iter()
            .filter(|o| !o.sending)
            .map(|o| o.generation)
            .collect();
        Task::batch(waiting.into_iter().map(|g| self.send_outgoing(g)))
    }

    /// Runs on without a window: frees what only the window needed and,
    /// the first time, says that mail is still being checked.
    fn hide_window(&mut self) -> Task<Message> {
        tracing::info!("window closed; running in the background");
        self.forget_window();
        if self.settings.background_hint_shown {
            return Task::none();
        }
        self.settings.background_hint_shown = true;
        self.settings.save();
        cosmic::task::future(async {
            let shown = tokio::task::spawn_blocking(|| {
                let handle = notify_rust::Notification::new()
                    .appname(&fl!("app-title"))
                    .icon(APP_ID)
                    .summary(&fl!("background-hint-title"))
                    .body(&fl!("background-hint-body"))
                    .hint(notify_rust::Hint::DesktopEntry(APP_ID.into()))
                    .action("quit", &fl!("quit"))
                    .show()?;
                let mut quit = false;
                handle.wait_for_action(|action| quit = action == "quit");
                Ok::<_, notify_rust::error::Error>(quit)
            })
            .await;
            match shown {
                Ok(Ok(true)) => return Message::Quit,
                Ok(Err(e)) => tracing::warn!("could not show notification: {e}"),
                _ => {}
            }
            Message::Done(Ok(()))
        })
    }

    /// Saves the open composer's draft before it is replaced, unless there
    /// is nothing in it worth keeping (see [`Composer::worth_keeping`]).
    fn save_replaced_composer(&mut self) -> Task<Message> {
        if self.composer.as_ref().is_some_and(Composer::worth_keeping) {
            self.save_draft(false)
        } else {
            Task::none()
        }
    }

    /// A new, empty message, showing the window.
    fn compose_new(&mut self) -> Task<Message> {
        let show = self.show_window();
        let compose = cosmic::Application::update(self, Message::Compose(ComposeKind::New));
        Task::batch([show, compose])
    }

    /// Shows message `id` (from the panel applet), in the folder it is in.
    fn open_from_outside(&mut self, id: MessageId) -> Task<Message> {
        let summary = self
            .service
            .as_ref()
            .ok()
            .and_then(|s| s.conversation(id).ok())
            .and_then(|c| c.into_iter().find(|m| m.id == id));
        match summary {
            Some(m) => cosmic::Application::update(
                self,
                Message::NotificationClicked(m.account_id, m.folder_id, Some(id)),
            ),
            None => self.show_window(),
        }
    }

    /// Opens the composer for a `mailto:` link, showing the window.
    fn compose_mailto(&mut self, url: &str) -> Task<Message> {
        let Some(draft) = mail_core::compose::from_mailto(url) else {
            tracing::warn!("not a mailto link");
            return self.show_window();
        };
        tracing::info!("composing from a mailto link");
        // A message being written is kept: its draft is saved first.
        let save = self.save_replaced_composer();
        self.composer = Some(Composer::new(
            fl!("new-message"),
            &self.accounts,
            None,
            draft,
        ));
        Task::batch([save, self.show_window()])
    }

    /// The main window has closed: drops it and what only it needed.
    fn forget_window(&mut self) {
        self.core.set_main_window_id(None);
        self.resizing = None;
        self.pages.clear();
        self.renderer.retain([]);
        self.reader_measured.set(0.0);
    }

    /// Opens the main window again after it was closed, or raises it.
    fn show_window(&mut self) -> Task<Message> {
        if let Some(id) = self.core.main_window_id() {
            return cosmic::iced::window::gain_focus(id);
        }
        tracing::info!("opening the window");
        let (id, opened) = cosmic::iced::window::open(crate::background::window_settings());
        self.core.set_main_window_id(Some(id));
        let title = self.set_window_title(self.window_title(), id);
        Task::batch([opened.discard(), title])
    }

    /// The new messages to notify about: those in an inbox or a folder
    /// picked in Settings, and not announced before.
    fn worth_announcing(&mut self, messages: Vec<MessageSummary>) -> Vec<MessageSummary> {
        const REMEMBER: usize = 1000;
        let mut fresh = Vec::with_capacity(messages.len());
        for m in messages {
            let wanted = self.roles.get(&m.folder_id) == Some(&FolderRole::Inbox)
                || self.settings.notify_folders.contains(&m.folder_id);
            if !wanted {
                continue;
            }
            if let Some(id) = &m.message_id {
                if self.notified.contains(id) {
                    continue;
                }
                self.notified.push_back(id.clone());
                if self.notified.len() > REMEMBER {
                    self.notified.pop_front();
                }
            }
            fresh.push(m);
        }
        fresh
    }

    /// Shows the inboxes' unread count on the app icon when it changes.
    /// Checks signed and opens encrypted messages that are shown expanded
    /// and not looked at yet.
    fn unlock_missing(&mut self) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let wanted: Vec<MessageId> = self
            .expanded
            .iter()
            .copied()
            .filter(|id| !self.secure.contains_key(id))
            .filter(|id| {
                matches!(
                    self.bodies.get(id),
                    Some(BodyState::Loaded(b, ..)) if b.protection.is_some()
                )
            })
            .collect();
        Task::batch(wanted.into_iter().map(|id| {
            self.secure.insert(id, Secure::Opening);
            let service = service.clone();
            cosmic::task::future(async move {
                Message::Unlocked(id, service.unlock(id).await.map_err(|e| e.to_string()))
            })
        }))
    }

    /// Opens or closes the composer's own window to match: open while a
    /// message is being written in a window (by setting, or popped out),
    /// unless it was put back in the main window; closed with the message.
    fn sync_composer_window(&mut self) -> Task<Message> {
        if self.composer.is_none() {
            self.composer_docked = false;
            self.composer_popped = false;
            return match self.composer_window.take() {
                Some(id) => cosmic::iced::window::close(id),
                None => Task::none(),
            };
        }
        let wanted = (self.settings.composer_window || self.composer_popped)
            && !self.composer_docked
            && self.core.main_window_id().is_some();
        if !wanted || self.composer_window.is_some() {
            return Task::none();
        }
        tracing::info!("opening the composer in its own window");
        let (id, opened) =
            cosmic::iced::window::open(crate::background::composer_window_settings());
        self.composer_window = Some(id);
        if let Some(composer) = &mut self.composer {
            composer.windowed = true;
        }
        let title = self.set_window_title(fl!("new-message"), id);
        Task::batch([opened.discard(), title])
    }

    /// The list's title: the folder (or search) and its unread count.
    fn list_heading(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let name = if !self.search.trim().is_empty() {
            fl!("search-results")
        } else {
            match self.active {
                Mailbox::Combined(role) => sidebar::role_label(role),
                Mailbox::Folder(id) => self
                    .folders
                    .values()
                    .flatten()
                    .find(|f| f.id == id)
                    .map(sidebar::folder_label)
                    .unwrap_or_default(),
                Mailbox::Starred => fl!("starred"),
            }
        };
        let unread = self.messages.iter().filter(|m| m.unread).count();
        let mut row = widget::row::with_capacity(2)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .push(widget::text::title3(name).wrapping(cosmic::iced::widget::text::Wrapping::None));
        if unread > 0 {
            row = row.push(
                widget::container(
                    widget::text::caption_heading(fl!("unread-count", count = unread))
                        .wrapping(cosmic::iced::widget::text::Wrapping::None),
                )
                .padding([2, spacing.space_xs])
                .class(cosmic::theme::Container::custom(|theme| {
                    let accent: cosmic::iced::Color = theme.cosmic().accent.base.into();
                    cosmic::iced::widget::container::Style {
                        background: Some(accent.scale_alpha(0.18).into()),
                        text_color: Some(accent),
                        border: cosmic::iced::Border {
                            radius: 10.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }
                })),
            );
        }
        row.into()
    }

    fn reload_outbox(&mut self) {
        if let Ok(service) = &self.service {
            self.queued = service.outbox().unwrap_or_default();
        }
        if self.queued.is_empty() && self.outbox_open {
            self.outbox_open = false;
            self.core.window.show_context = false;
        }
    }

    /// The outbox panel: each waiting message with when it goes out (or
    /// why it has not), and Send now / Edit / Cancel.
    fn outbox_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        if self.queued.is_empty() {
            return widget::text::body(fl!("outbox-empty")).into();
        }
        let now = chrono::Utc::now();
        let mut list = widget::column::with_capacity(self.queued.len()).spacing(spacing.space_s);
        for item in &self.queued {
            let m = &item.message;
            let subject = if m.subject.trim().is_empty() {
                fl!("outbox-no-subject")
            } else {
                m.subject.clone()
            };
            let who =
                m.to.iter()
                    .chain(&m.cc)
                    .map(|a| a.display().to_owned())
                    .collect::<Vec<_>>()
                    .join(", ");
            let status = match &item.last_error {
                Some(error) if item.send_at <= now => fl!("outbox-waiting", error = error.clone()),
                _ => fl!(
                    "outbox-sends-at",
                    when = item
                        .send_at
                        .with_timezone(&chrono::Local)
                        .format("%a %b %-d, %H:%M")
                        .to_string()
                ),
            };
            let id = item.id;
            list = list.push(
                widget::container(
                    widget::column::with_capacity(4)
                        .spacing(spacing.space_xxs)
                        .push(widget::text::heading(subject))
                        .push(widget::text::caption(fl!("outbox-to", who = who)))
                        .push(widget::text::body(status))
                        .push(
                            widget::flex_row(vec![
                                widget::button::suggested(fl!("send-now"))
                                    .on_press(Message::OutboxSendNow(id))
                                    .into(),
                                widget::button::standard(fl!("edit"))
                                    .on_press(Message::OutboxEdit(id))
                                    .into(),
                                widget::button::destructive(fl!("cancel"))
                                    .on_press(Message::OutboxCancel(id))
                                    .into(),
                            ])
                            .row_spacing(spacing.space_xxs)
                            .column_spacing(spacing.space_xs),
                        ),
                )
                .padding(spacing.space_s)
                .width(Length::Fill)
                .class(cosmic::theme::Container::Card),
            );
        }
        list.into()
    }

    /// Inbox unread count, on the window title and the app icon, when it
    /// changes.
    fn update_badge(&mut self) -> Task<Message> {
        let count = self.inbox_unread();
        if self.badge == Some(count) {
            return Task::none();
        }
        self.badge = Some(count);
        let title = match self.core.main_window_id() {
            Some(id) => self.set_window_title(self.window_title(), id),
            None => Task::none(),
        };
        let Some(connection) = self.dbus.clone() else {
            return title;
        };
        let badge = cosmic::task::future(async move {
            crate::badge::set_count(connection, count).await;
            Message::Done(Ok(()))
        });
        Task::batch([title, badge])
    }

    fn inbox_unread(&self) -> u32 {
        self.folders
            .values()
            .flatten()
            .filter(|f| f.role == Some(FolderRole::Inbox))
            .map(|f| f.unread)
            .sum()
    }

    /// "COSMIC Mail", or "COSMIC Mail (3)" with unread mail in the inboxes
    /// (COSMIC's dock shows no badges yet, so the title carries the count).
    fn window_title(&self) -> String {
        match self.inbox_unread() {
            0 => fl!("app-title"),
            count => fl!("app-title-unread", count = count),
        }
    }

    fn clear_reader(&mut self) {
        self.move_menu = false;
        self.pages.clear();
        self.select_text.clear();
        self.hover = None;
        self.conversation.clear();
        self.bodies.clear();
        self.expanded.clear();
    }

    /// Shows a cached body at once or starts downloading it.
    fn load_body(&mut self, id: MessageId) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        if matches!(
            self.bodies.get(&id),
            Some(BodyState::Loaded(..) | BodyState::Loading)
        ) {
            return Task::none();
        }
        match service.cached_body(id) {
            Ok(Some(body)) => {
                self.bodies.insert(id, BodyState::loaded(body));
                Task::none()
            }
            _ => {
                self.bodies.insert(id, BodyState::Loading);
                cosmic::task::future(async move {
                    Message::BodyLoaded(id, service.body(id).await.map_err(|e| e.to_string()))
                })
            }
        }
    }

    /// Loads bodies of expanded messages that have none yet (e.g. a reply
    /// that just arrived in the open conversation).
    fn load_missing_bodies(&mut self) -> Task<Message> {
        let missing: Vec<MessageId> = self
            .expanded
            .iter()
            .copied()
            .filter(|id| !self.bodies.contains_key(id))
            .collect();
        Task::batch(
            missing
                .into_iter()
                .map(|id| self.load_body(id))
                .collect::<Vec<_>>(),
        )
    }

    /// The messages an action on conversation head `id` applies to: those
    /// of the conversation in the same folder.
    fn thread_ids(&self, id: MessageId) -> Vec<MessageId> {
        let Some(head) = self.messages.iter().find(|m| m.id == id) else {
            return vec![id];
        };
        let ids: Vec<MessageId> = self
            .conversation
            .iter()
            .filter(|m| m.folder_id == head.folder_id && self.selected == Some(id))
            .map(|m| m.id)
            .collect();
        if ids.is_empty() { vec![id] } else { ids }
    }

    /// Actions for several picked conversations.
    fn bulk_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let action = |icon_name: &'static str, label: String, message: Message| {
            widget::button::standard(label)
                .leading_icon(icon::from_name(icon_name))
                .on_press(message)
        };
        let buttons = widget::flex_row(vec![
            action(
                "mail-archive-symbolic",
                fl!("archive"),
                Message::BulkMove(Some(Destination::Archive)),
            )
            .into(),
            action(
                "mail-mark-junk-symbolic",
                fl!("junk"),
                Message::BulkMove(Some(Destination::Junk)),
            )
            .into(),
            action(
                "user-trash-symbolic",
                fl!("delete"),
                Message::BulkMove(None),
            )
            .into(),
            action(
                "mail-read-symbolic",
                fl!("mark-read"),
                Message::BulkRead(false),
            )
            .into(),
            action(
                "mail-unread-symbolic",
                fl!("mark-unread"),
                Message::BulkRead(true),
            )
            .into(),
        ])
        .row_spacing(spacing.space_xs)
        .column_spacing(spacing.space_xs);
        let column = widget::column::with_capacity(4)
            .spacing(spacing.space_m)
            .align_x(Alignment::Center)
            .push(widget::text::title3(fl!(
                "picked-count",
                count = self.picked.len()
            )))
            .push(buttons)
            .push(
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .push(widget::button::text(fl!("select-all")).on_press(Message::PickAll))
                    .push(
                        widget::button::text(fl!("clear-selection")).on_press(Message::ClearPicked),
                    ),
            );
        widget::container(column)
            .center(Length::Fill)
            .padding(spacing.space_l)
            .into()
    }

    /// Starts an undo window for an action; it reaches the server when the
    /// window closes unless Undo is pressed.
    fn defer(
        &mut self,
        ids: Vec<MessageId>,
        kind: PendingKind,
        conversations: usize,
    ) -> Task<Message> {
        if ids.is_empty() {
            return Task::none();
        }
        self.pending_gen += 1;
        let generation = self.pending_gen;
        self.pending.push(Pending {
            generation,
            ids,
            kind,
        });
        let text = match kind {
            PendingKind::Move(Destination::Archive) => fl!("undo-archived", count = conversations),
            PendingKind::Move(Destination::Junk) => fl!("undo-junk", count = conversations),
            PendingKind::Move(_) => fl!("undo-moved", count = conversations),
            PendingKind::Delete => fl!("undo-deleted", count = conversations),
            PendingKind::MarkRead => fl!("undo-marked-read", count = conversations),
        };
        let toast = widget::toaster::Toast::new(text)
            .duration(widget::toaster::Duration::Custom(UNDO_WINDOW))
            .action(fl!("undo"), move |_| Message::Undo(generation));
        let toast = self.toasts.push(toast).map(cosmic::Action::App);
        let commit = cosmic::task::future(async move {
            tokio::time::sleep(UNDO_WINDOW).await;
            Message::CommitPending(generation)
        });
        Task::batch([toast, commit])
    }

    /// The messages of conversation `head` in the folder it is listed from.
    fn folder_thread_ids(&self, head: MessageId) -> Vec<MessageId> {
        let Some(summary) = self.messages.iter().find(|m| m.id == head) else {
            return vec![head];
        };
        let Ok(service) = &self.service else {
            return vec![head];
        };
        let ids: Vec<MessageId> = service
            .conversation(head)
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.folder_id == summary.folder_id)
            .map(|m| m.id)
            .collect();
        if ids.is_empty() { vec![head] } else { ids }
    }

    fn set_unread_many(&mut self, ids: Vec<MessageId>, unread: bool) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        cosmic::task::future(async move {
            Message::Done(
                service
                    .set_unread_many(&ids, unread)
                    .await
                    .map_err(|e| e.to_string()),
            )
        })
    }

    fn set_unread(&mut self, id: MessageId, unread: bool) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        if let Some(m) = self.messages.iter_mut().find(|m| m.id == id) {
            m.unread = unread;
        }
        cosmic::task::future(async move {
            Message::Done(
                service
                    .set_unread(id, unread)
                    .await
                    .map_err(|e| e.to_string()),
            )
        })
    }

    /// Re-reads accounts, folders and messages from the cache.
    fn reload(&mut self) {
        let Ok(service) = &self.service else { return };
        self.accounts = service.accounts().unwrap_or_default();
        self.my_addresses = self
            .accounts
            .iter()
            .map(|a| a.config.email.clone())
            .collect();
        self.rebuild_nav();
        self.account_labels = self
            .accounts
            .iter()
            .map(|a| a.config.email.clone())
            .collect();
        self.reload_messages();
    }

    fn rebuild_nav(&mut self) {
        let Ok(service) = &self.service else { return };
        self.folders = self
            .accounts
            .iter()
            .map(|a| (a.id, service.folders(a.id).unwrap_or_default()))
            .collect();
        self.roles = self
            .folders
            .values()
            .flatten()
            .filter_map(|f| Some((f.id, f.role?)))
            .collect();
        self.starred = service.starred_count().unwrap_or(0);
        self.move_targets = self
            .folders
            .iter()
            .map(|(account, folders)| {
                // The first entry is the label shown before a choice.
                let names = std::iter::once(fl!("move-to"))
                    .chain(folders.iter().map(sidebar::folder_label))
                    .collect();
                let ids = folders.iter().map(|f| f.id).collect();
                (*account, (names, ids))
            })
            .collect();
        // Keep the current view if it still exists, else show the inbox.
        let valid = match self.active {
            Mailbox::Folder(id) => self.folders.values().flatten().any(|f| f.id == id),
            Mailbox::Combined(_) => self.accounts.len() > 1,
            Mailbox::Starred => true,
        };
        if !valid {
            self.active = match self.accounts.first().and_then(|a| self.inbox_of(a.id)) {
                Some(inbox) if self.accounts.len() == 1 => Mailbox::Folder(inbox),
                _ => Mailbox::Combined(FolderRole::Inbox),
            };
        }
    }

    fn folder_exists(&self, folder: FolderId) -> bool {
        self.folders.values().flatten().any(|f| f.id == folder)
    }

    fn inbox_of(&self, account: AccountId) -> Option<FolderId> {
        self.folders
            .get(&account)?
            .iter()
            .find(|f| f.role == Some(FolderRole::Inbox))
            .map(|f| f.id)
    }

    fn account_of_folder(&self, folder: FolderId) -> Option<AccountId> {
        self.folders
            .iter()
            .find(|(_, fs)| fs.iter().any(|f| f.id == folder))
            .map(|(a, _)| *a)
    }

    fn reload_messages(&mut self) {
        let Ok(service) = &self.service else { return };
        let searching = !self.search.trim().is_empty();
        let result = match self.active_mailbox() {
            _ if searching => service.search(&self.search, SEARCH_LIMIT),
            Some(Mailbox::Folder(id)) => service.threads(id, LIST_LIMIT),
            Some(Mailbox::Combined(role)) => service.role_threads(role, LIST_LIMIT),
            Some(Mailbox::Starred) => service.starred_threads(LIST_LIMIT),
            None => service.unified_threads(LIST_LIMIT),
        };
        let filter = self.list_filter;
        // The open conversation stays listed even once it no longer
        // matches (e.g. it was just read under the Unread filter).
        let keep = self.selected;
        let result = result.map(|list| {
            list.into_iter()
                .filter(|m| {
                    Some(m.id) == keep
                        || match filter {
                            ListFilter::All => true,
                            ListFilter::Unread => m.unread,
                            ListFilter::Starred => m.flagged,
                        }
                })
                .collect::<Vec<_>>()
        });
        let selected_thread = self
            .selected
            .and_then(|id| self.messages.iter().find(|m| m.id == id))
            .map(|m| (m.thread_key.clone(), m.folder_id));
        self.messages = result.unwrap_or_default();
        // Conversations waiting out their undo window stay hidden, or
        // read when being marked read.
        let ids_of = |read: bool| -> HashSet<MessageId> {
            self.pending
                .iter()
                .filter(|p| matches!(p.kind, PendingKind::MarkRead) == read)
                .flat_map(|p| p.ids.iter().copied())
                .collect()
        };
        let (hidden, read) = (ids_of(false), ids_of(true));
        self.messages.retain(|m| !hidden.contains(&m.id));
        for m in self.messages.iter_mut().filter(|m| read.contains(&m.id)) {
            m.unread = false;
        }
        self.picked
            .retain(|id| self.messages.iter().any(|m| m.id == *id));
        let Some(id) = self.selected else { return };
        // A new reply makes a different message the conversation's head.
        let head = self.messages.iter().find(|m| m.id == id).or_else(|| {
            let (key, folder) = selected_thread.as_ref()?;
            key.as_ref()?;
            self.messages
                .iter()
                .find(|m| m.thread_key == *key && m.folder_id == *folder)
        });
        match head.map(|m| m.id) {
            Some(head) => {
                self.selected = Some(head);
                if let Ok(convo) = service.conversation(head) {
                    for m in &convo {
                        if !self.conversation.iter().any(|c| c.id == m.id) {
                            self.expanded.insert(m.id);
                        }
                    }
                    self.conversation = convo;
                }
            }
            None => {
                self.selected = None;
                self.clear_reader();
            }
        }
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
