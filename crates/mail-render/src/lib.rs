// SPDX-License-Identifier: GPL-3.0-only

//! Renders email HTML and CSS to pixels with Blitz, a Rust HTML/CSS engine:
//! no WebView, no JavaScript.
//!
//! Networking is off unless asked for: the document's loader serves `data:`
//! URLs (inline images) and refuses everything else, so remote images,
//! style sheets and fonts — and the tracking pixels among them — are never
//! requested. With `allow_remote`, `http(s)` images are fetched with limits
//! on count, size and time.
//!
//! Blitz documents cannot move between threads, so one renderer thread owns
//! them; [`Renderer`] talks to it over a channel.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{BaseDocument, DocumentConfig};
use blitz_html::HtmlDocument;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::{ColorScheme, Viewport};
use tokio::sync::oneshot;

/// Pages taller than this (in CSS pixels) are cut off. About 40 screens.
const MAX_HEIGHT: f32 = 100_000.0;
/// Pages are painted in strips this tall (physical pixels): GPUs limit
/// texture size, and no single huge buffer is needed.
pub const TILE_HEIGHT: u32 = 4096;
/// Strips painted by each [`Renderer::paint_more`] call. Small batches let
/// a newly opened message jump ahead of the rest of a long one.
const STRIPS_PER_JOB: usize = 2;
/// Pixel memory a page may use; very tall pages are painted at a lower
/// scale to stay within it.
const MAX_PIXEL_BYTES: f64 = 512.0 * 1024.0 * 1024.0;
/// Widest canvas painted for content that overflows the pane.
const MAX_WIDTH: f32 = 4_000.0;
/// Documents kept for link lookups and for painting the rest of a page.
/// Pages still being painted for messages on screen are kept beyond this,
/// up to [`MAX_DOCUMENTS`], so several long messages do not evict each
/// other before they are finished.
const KEEP_DOCUMENTS: usize = 6;
const MAX_DOCUMENTS: usize = 16;
/// Remote image limits.
const MAX_REMOTE: usize = 60;
const MAX_REMOTE_BYTES: usize = 8 * 1024 * 1024;
const REMOTE_WAIT: Duration = Duration::from_secs(10);

/// Error for a job dropped because its message is no longer shown (see
/// [`Renderer::retain`]) or a newer render of it is queued.
pub const CANCELLED: &str = "cancelled";

/// Error from [`Renderer::paint_more`] when the page's document was let go
/// (too many open): render it again.
pub const EVICTED: &str = "the page is no longer kept";

/// Light background and safe defaults under the email's own styles.
const BASE_STYLE: &str = "html{background:#ffffff;color:#1f1f1f;font-family:sans-serif}body{margin:16px;overflow-wrap:break-word}";

/// Blitz's default sheet and ours, parsed once. As user-agent sheets they
/// rank below everything the email says, its old attributes included
/// (`<body leftmargin="0">`), as a browser's own defaults do.
fn base_stylesheets() -> Vec<blitz_dom::UserAgentStylesheet> {
    use blitz_dom::UserAgentStylesheet;
    static SHEET: std::sync::LazyLock<UserAgentStylesheet> =
        std::sync::LazyLock::new(|| UserAgentStylesheet::parse(BASE_STYLE));
    vec![UserAgentStylesheet::default_sheet(), SHEET.clone()]
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// Layout width in CSS pixels.
    pub width: u32,
    /// Display scale (physical pixels per CSS pixel).
    pub scale: f32,
    pub allow_remote: bool,
    /// Paint dark: lightness is inverted (hues kept), images left as they are.
    pub dark: bool,
}

/// One painted strip of a page: RGBA pixels, `width` × `height`.
///
/// Where the content is no wider than the pane, strips are the pane's width;
/// stretches with wider content (a wide table) are painted `Page::width`
/// wide and marked `wide`, so they can scroll sideways on their own while
/// the rest of the message stays put, as in a browser.
#[derive(Clone)]
pub struct Strip {
    pub pixels: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub wide: bool,
}

/// A rendered email as RGBA pixels.
#[derive(Clone)]
pub struct Page {
    pub key: u64,
    /// Identifies this render, for [`Renderer::paint_more`]: a message
    /// rendered again (even with the same options) gets a new one.
    pub generation: u64,
    pub options: Options,
    /// Physical size of the whole page.
    pub width: u32,
    pub height: u32,
    /// Display scale the page was painted at (may be below the requested
    /// scale for very tall pages).
    pub scale: f32,
    /// Strips from the top. Only the first is painted by [`Renderer::render`]
    /// so the message shows quickly; [`Renderer::paint_more`] adds the rest.
    pub tiles: Vec<Strip>,
    /// Strips below `tiles` still to be painted.
    pub more: bool,
    /// Remote resources that were not loaded.
    pub blocked: usize,
    /// The page was taller than the limit and was cut off.
    pub truncated: bool,
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("key", &self.key)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("tiles", &self.tiles.len())
            .field("more", &self.more)
            .field("blocked", &self.blocked)
            .finish()
    }
}

/// Rows of a painted strip repainted after the text selection changed:
/// replace rows `top..top + height` of strip number `strip` (counting from
/// the page's first) with `pixels` (`width` × `height` RGBA).
#[derive(Clone)]
pub struct Patch {
    pub strip: usize,
    pub top: u32,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// A page's text selection, from [`Renderer::select`].
#[derive(Clone, Default)]
pub struct Selection {
    /// The selected text, if any.
    pub text: Option<String>,
    /// Painted rows that changed.
    pub patches: Vec<Patch>,
}

impl std::fmt::Debug for Selection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Selection")
            .field("chars", &self.text.as_ref().map(|t| t.chars().count()))
            .field("patches", &self.patches.len())
            .finish()
    }
}

/// Further strips of a page, from [`Renderer::paint_more`].
#[derive(Clone)]
pub struct Strips {
    pub tiles: Vec<Strip>,
    pub more: bool,
}

impl std::fmt::Debug for Strips {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Strips")
            .field("tiles", &self.tiles.len())
            .field("more", &self.more)
            .finish()
    }
}

enum Job {
    Render {
        key: u64,
        html: String,
        options: Options,
        reply: oneshot::Sender<Result<Page, String>>,
    },
    PaintMore {
        key: u64,
        generation: u64,
        reply: oneshot::Sender<Result<Strips, String>>,
    },
    LinkAt {
        key: u64,
        x: f32,
        y: f32,
        reply: oneshot::Sender<Option<String>>,
    },
    Select {
        key: u64,
        generation: u64,
        span: Option<((f32, f32), (f32, f32))>,
        reply: oneshot::Sender<Result<Selection, String>>,
    },
}

/// Keys whose jobs are still wanted; `None` until [`Renderer::retain`] is
/// first called, meaning all of them.
type Live = Arc<Mutex<Option<HashSet<u64>>>>;

/// Handle to the renderer thread. Cheap to clone.
#[derive(Clone)]
pub struct Renderer {
    jobs: std::sync::mpsc::Sender<Job>,
    live: Live,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    pub fn new() -> Self {
        let (jobs, rx) = std::sync::mpsc::channel::<Job>();
        let live: Live = Arc::default();
        let thread_live = live.clone();
        std::thread::Builder::new()
            .name("mail-render".into())
            .spawn(move || run(rx, thread_live))
            .expect("renderer thread starts");
        Self { jobs, live }
    }

    /// Only messages in `keys` are on screen: queued jobs for any other key
    /// are answered with [`CANCELLED`] instead of being run, so moving on
    /// from a long email does not wait for it to finish.
    pub fn retain(&self, keys: impl IntoIterator<Item = u64>) {
        let keys: HashSet<u64> = keys.into_iter().collect();
        if let Ok(mut live) = self.live.lock() {
            *live = Some(keys);
        }
    }

    /// Lays out `html` and paints its first strip. `key` identifies the
    /// message for later [`Self::paint_more`] and [`Self::link_at`] calls.
    pub async fn render(&self, key: u64, html: String, options: Options) -> Result<Page, String> {
        let (reply, rx) = oneshot::channel();
        self.jobs
            .send(Job::Render {
                key,
                html,
                options,
                reply,
            })
            .map_err(|_| "renderer stopped".to_string())?;
        rx.await.map_err(|_| "renderer stopped".to_string())?
    }

    /// Paints the next strips of `key`'s page from render `generation`
    /// ([`Page::generation`]). Errors: [`CANCELLED`] when that render was
    /// replaced or the message is off screen, [`EVICTED`] when it must be
    /// rendered again, anything else when painting failed.
    pub async fn paint_more(&self, key: u64, generation: u64) -> Result<Strips, String> {
        let (reply, rx) = oneshot::channel();
        self.jobs
            .send(Job::PaintMore {
                key,
                generation,
                reply,
            })
            .map_err(|_| "renderer stopped".to_string())?;
        rx.await.map_err(|_| "renderer stopped".to_string())?
    }

    /// [`Self::render`] followed by [`Self::paint_more`] until the whole
    /// page is painted.
    pub async fn render_all(
        &self,
        key: u64,
        html: String,
        options: Options,
    ) -> Result<Page, String> {
        let mut page = self.render(key, html, options).await?;
        while page.more {
            let strips = self.paint_more(key, page.generation).await?;
            page.tiles.extend(strips.tiles);
            page.more = strips.more;
        }
        Ok(page)
    }

    /// Selects the text of `key`'s page (render `generation`) from one
    /// CSS-pixel position to another, as a pointer dragged from `from` to
    /// `to` would; `None` clears the selection. Returns the selected text
    /// and the painted rows that changed.
    pub async fn select(
        &self,
        key: u64,
        generation: u64,
        span: Option<((f32, f32), (f32, f32))>,
    ) -> Result<Selection, String> {
        let (reply, rx) = oneshot::channel();
        self.jobs
            .send(Job::Select {
                key,
                generation,
                span,
                reply,
            })
            .map_err(|_| "renderer stopped".to_string())?;
        rx.await.map_err(|_| "renderer stopped".to_string())?
    }

    /// The link under CSS-pixel position (x, y) of a rendered page.
    pub async fn link_at(&self, key: u64, x: f32, y: f32) -> Option<String> {
        let (reply, rx) = oneshot::channel();
        self.jobs.send(Job::LinkAt { key, x, y, reply }).ok()?;
        rx.await.ok()?
    }
}

/// A rendered document, kept for link lookups and further painting.
struct Kept {
    key: u64,
    generation: u64,
    doc: BaseDocument,
    painting: Painting,
}

/// Where painting a page has got to.
struct Painting {
    options: Options,
    scale: f32,
    height: u32,
    /// Top of the next strip to paint (physical pixels).
    next_y: u32,
    /// Pictures that dark mode leaves alone.
    pictures: Vec<(u32, u32, u32, u32)>,
    /// Physical width of strips without wide content.
    pane_width: u32,
    /// Physical rows `[top, bottom)` with content wider than the pane, and
    /// the width they are painted at. Sorted, not overlapping.
    wide: Vec<(u32, u32, u32)>,
    /// Strips painted so far: top, height and width (physical).
    strips: Vec<(u32, u32, u32)>,
    /// Physical rows the text selection covers, to repaint when it changes.
    selected_rows: Option<(u32, u32)>,
}

impl Painting {
    fn more(&self) -> bool {
        self.next_y < self.height
    }
}

/// The next job to run: link lookups first (a click is waiting), then
/// renders (a message is waiting to show), then the rest of long pages.
fn next_job(queue: &mut VecDeque<Job>) -> Option<Job> {
    let position = queue
        .iter()
        .position(|j| matches!(j, Job::LinkAt { .. } | Job::Select { .. }))
        .or_else(|| queue.iter().position(|j| matches!(j, Job::Render { .. })))
        .or(if queue.is_empty() { None } else { Some(0) })?;
    queue.remove(position)
}

fn run(rx: std::sync::mpsc::Receiver<Job>, live: Live) {
    // Remote fetches run here; documents stay on this thread.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("fetch runtime");
    let mut documents: VecDeque<Kept> = VecDeque::new();
    let mut queue: VecDeque<Job> = VecDeque::new();
    // Renders waiting for remote images. They wait here, not on this
    // thread, so other messages and link clicks are served meanwhile.
    let mut waiting: Vec<Waiting> = Vec::new();
    let mut generations = 0u64;
    let is_live = |key: u64| {
        live.lock()
            .map(|l| l.as_ref().is_none_or(|keys| keys.contains(&key)))
            .unwrap_or(true)
    };

    loop {
        // Finish renders whose downloads are done (or took too long).
        let mut i = 0;
        while i < waiting.len() {
            let w = &mut waiting[i];
            w.started.doc.handle_messages();
            let gone = !is_live(w.key);
            if !gone && w.started.waiting() && Instant::now() < w.deadline {
                i += 1;
                continue;
            }
            let w = waiting.swap_remove(i);
            if gone {
                let _ = w.reply.send(Err(CANCELLED.to_owned()));
                continue;
            }
            let finished =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| finish(w.started)))
                    .or_else(|_| {
                        tracing::warn!("render crashed; retrying without scroll-area expansion");
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            render(&w.html, w.options, runtime.handle(), false)
                        }))
                    })
                    .map_err(|_| "the renderer crashed on this message".to_string());
            let result = keep(
                &mut documents,
                &mut generations,
                &is_live,
                w.key,
                w.since,
                finished,
            );
            let _ = w.reply.send(result);
        }

        if queue.is_empty() {
            if waiting.is_empty() {
                match rx.recv() {
                    Ok(job) => queue.push_back(job),
                    Err(_) => break,
                }
            } else {
                match rx.recv_timeout(Duration::from_millis(40)) {
                    Ok(job) => queue.push_back(job),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        queue.extend(rx.try_iter());
        let Some(job) = next_job(&mut queue) else {
            continue;
        };
        match job {
            Job::Render {
                key,
                html,
                options,
                reply,
            } => {
                let superseded = queue
                    .iter()
                    .any(|j| matches!(j, Job::Render { key: k, .. } if *k == key));
                if superseded || !is_live(key) {
                    let _ = reply.send(Err(CANCELLED.to_owned()));
                    continue;
                }
                // A new render of a message replaces one still waiting.
                if let Some(i) = waiting.iter().position(|w| w.key == key) {
                    let _ = waiting.swap_remove(i).reply.send(Err(CANCELLED.to_owned()));
                }
                let since = Instant::now();
                let attempt = |expand: bool| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        start(&html, options, runtime.handle(), expand)
                    }))
                };
                // If a render crashes, try once more without expanding scroll
                // areas before giving up on the message.
                let started = attempt(true)
                    .or_else(|_| {
                        tracing::warn!("render crashed; retrying without scroll-area expansion");
                        attempt(false)
                    })
                    .map_err(|_| "the renderer crashed on this message".to_string());
                match started {
                    Ok(started) if started.waiting() => waiting.push(Waiting {
                        key,
                        started,
                        deadline: since + REMOTE_WAIT,
                        since,
                        html,
                        options,
                        reply,
                    }),
                    Ok(started) => {
                        let finished =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                finish(started)
                            }))
                            .or_else(|_| {
                                tracing::warn!(
                                    "render crashed; retrying without scroll-area expansion"
                                );
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    render(&html, options, runtime.handle(), false)
                                }))
                            })
                            .map_err(|_| "the renderer crashed on this message".to_string());
                        let result = keep(
                            &mut documents,
                            &mut generations,
                            &is_live,
                            key,
                            since,
                            finished,
                        );
                        let _ = reply.send(result);
                    }
                    Err(e) => {
                        tracing::warn!("render failed: {e}");
                        let _ = reply.send(Err(e));
                    }
                }
            }
            Job::PaintMore {
                key,
                generation,
                reply,
            } => {
                let superseded = queue
                    .iter()
                    .any(|j| matches!(j, Job::Render { key: k, .. } if *k == key));
                let kept = documents.iter_mut().find(|k| k.key == key);
                let result = match kept {
                    _ if superseded || !is_live(key) => Err(CANCELLED.to_owned()),
                    Some(kept) if kept.generation == generation => {
                        let painted =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                paint_strips(&mut kept.doc, &mut kept.painting, STRIPS_PER_JOB)
                            }));
                        match painted {
                            Ok(tiles) => Ok(Strips {
                                tiles,
                                more: kept.painting.more(),
                            }),
                            Err(_) => {
                                documents.retain(|k| k.key != key);
                                Err("the renderer crashed on this message".to_owned())
                            }
                        }
                    }
                    // Rendered again meanwhile.
                    Some(_) => Err(CANCELLED.to_owned()),
                    None => Err(EVICTED.to_owned()),
                };
                let _ = reply.send(result);
            }
            Job::Select {
                key,
                generation,
                span,
                reply,
            } => {
                // Only the latest of selections queued for the page.
                if queue
                    .iter()
                    .any(|j| matches!(j, Job::Select { key: k, .. } if *k == key))
                {
                    let _ = reply.send(Err(CANCELLED.to_owned()));
                    continue;
                }
                let result = match documents.iter_mut().find(|k| k.key == key) {
                    Some(kept) if kept.generation == generation => {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            select(&mut kept.doc, &mut kept.painting, span)
                        }))
                        .map_err(|_| "the renderer crashed on this message".to_owned())
                    }
                    Some(_) => Err(CANCELLED.to_owned()),
                    None => Err(EVICTED.to_owned()),
                };
                let _ = reply.send(result);
            }
            Job::LinkAt { key, x, y, reply } => {
                let link = documents
                    .iter()
                    .find(|k| k.key == key)
                    .and_then(|k| link_at(&k.doc, x, y));
                let _ = reply.send(link);
            }
        }
    }
}

/// A render waiting for its remote images.
struct Waiting {
    key: u64,
    started: Started,
    deadline: Instant,
    since: Instant,
    /// For a retry, should finishing crash.
    html: String,
    options: Options,
    reply: oneshot::Sender<Result<Page, String>>,
}

/// Keeps a finished render's document for painting and link lookups, and
/// returns its page.
fn keep(
    documents: &mut VecDeque<Kept>,
    generations: &mut u64,
    is_live: &dyn Fn(u64) -> bool,
    key: u64,
    since: Instant,
    finished: Result<(BaseDocument, Painting, Page), String>,
) -> Result<Page, String> {
    match finished {
        Ok((doc, painting, mut page)) => {
            *generations += 1;
            page.key = key;
            page.generation = *generations;
            documents.retain(|k| k.key != key);
            documents.push_back(Kept {
                key,
                generation: *generations,
                doc,
                painting,
            });
            evict(documents, is_live);
            tracing::debug!(
                width = page.width,
                height = page.height,
                blocked = page.blocked,
                more = page.more,
                ms = since.elapsed().as_millis() as u64,
                "rendered email"
            );
            Ok(page)
        }
        Err(e) => {
            tracing::warn!("render failed: {e}");
            Err(e)
        }
    }
}

/// Lets go of the oldest documents beyond [`KEEP_DOCUMENTS`], sparing
/// pages still being painted for messages on screen (up to
/// [`MAX_DOCUMENTS`]): evicting one only to render it again would never
/// let it finish.
fn evict(documents: &mut VecDeque<Kept>, is_live: &dyn Fn(u64) -> bool) {
    while documents.len() > KEEP_DOCUMENTS {
        let spare = |k: &Kept| k.painting.more() && is_live(k.key);
        let oldest_done = documents.iter().position(|k| !spare(k));
        match oldest_done {
            Some(index) => {
                documents.remove(index);
            }
            None if documents.len() > MAX_DOCUMENTS => {
                documents.pop_front();
            }
            None => break,
        }
    }
}

/// Height of the laid-out content (CSS pixels).
fn content_height(doc: &BaseDocument) -> f32 {
    let layout = doc.root_element().final_layout();
    layout.size.height.max(layout.scroll_height())
}

/// The canvas a page is painted on.
#[derive(Clone, Copy, PartialEq)]
struct Canvas {
    scale: f32,
    width: u32,
    height: u32,
    truncated: bool,
}

impl Canvas {
    /// Paints all of `content` (CSS height) at `css_width`, at `scale` or
    /// lower when the page would use too much memory.
    fn new(css_width: f32, content: f32, scale: f32) -> Self {
        let truncated = content > MAX_HEIGHT;
        let css_height = content.clamp(50.0, MAX_HEIGHT);
        let budget_scale =
            (MAX_PIXEL_BYTES / (f64::from(css_width) * f64::from(css_height) * 4.0)).sqrt() as f32;
        let scale = scale.min(budget_scale).max(0.5);
        Self {
            scale,
            width: (css_width * scale).round() as u32,
            height: (css_height * scale).ceil() as u32,
            truncated,
        }
    }

    fn viewport(&self) -> Viewport {
        Viewport::new(self.width, self.height, self.scale, ColorScheme::Light)
    }
}

/// A document parsed and laid out once, its remote images (if allowed)
/// still downloading.
struct Started {
    doc: BaseDocument,
    loader: Arc<Loader>,
    options: Options,
}

impl Started {
    /// Allowed downloads still on their way.
    fn waiting(&self) -> bool {
        self.loader.in_flight.load(Ordering::SeqCst) > 0
    }
}

/// [`start`] and [`finish`] in one go, waiting for downloads here.
fn render(
    html: &str,
    options: Options,
    runtime: &tokio::runtime::Handle,
    expand: bool,
) -> (BaseDocument, Painting, Page) {
    let mut started = start(html, options, runtime, expand);
    let deadline = Instant::now() + REMOTE_WAIT;
    while started.waiting() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(40));
        started.doc.handle_messages();
    }
    finish(started)
}

/// Fonts for a new document. Without one Blitz builds a fresh collection
/// per document and looks the system fonts up again on every email; clones
/// of one collection share that work (as Blitz's own browser does).
fn shared_fonts() -> blitz_dom::FontContext {
    use parley::fontique::{Blob, Collection, CollectionOptions, SourceCache};
    static FONTS: std::sync::OnceLock<blitz_dom::FontContext> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut fonts = blitz_dom::FontContext {
                source_cache: SourceCache::new_shared(),
                collection: Collection::new(CollectionOptions {
                    shared: false,
                    system_fonts: true,
                }),
            };
            fonts
                .collection
                .register_fonts(Blob::new(Arc::new(blitz_dom::BULLET_FONT) as _), None);
            fonts
        })
        .clone()
}

/// Parses `html` and lays it out; allowed remote images start downloading.
fn start(html: &str, options: Options, runtime: &tokio::runtime::Handle, expand: bool) -> Started {
    let scale = options.scale.max(0.5);
    let width = options.width.max(200);
    let physical_width = (width as f32 * scale).round() as u32;

    let loader = Arc::new(Loader {
        allow_remote: options.allow_remote,
        runtime: runtime.clone(),
        in_flight: Arc::new(AtomicUsize::new(0)),
        started: AtomicUsize::new(0),
        blocked: AtomicUsize::new(0),
    });
    let config = DocumentConfig {
        viewport: Some(Viewport::new(
            physical_width,
            (800.0 * scale) as u32,
            scale,
            ColorScheme::Light,
        )),
        net_provider: Some(loader.clone()),
        // Full layout on every pass: the scroll-area expansion edits styles
        // after the first layout, and incremental relayout can then trip
        // over stale layout-tree state.
        incremental: Some(false),
        font_ctx: Some(shared_fonts()),
        ua_stylesheets: base_stylesheets(),
        ..Default::default()
    };
    // Always parsed as HTML, as mail clients do: Blitz takes a page that
    // starts with an XHTML doctype or `<html xmlns=...>` for XML, and most
    // such email templates are not well-formed XML (an unclosed `<br>`
    // swallows the rest of its block). Anything before them stops that.
    let source = format!("<!---->{}", color_emoji(html));
    let mut doc = HtmlDocument::from_html(&source, config).into_inner();

    // Each layout pass costs as much as the first on long emails, so fixes
    // that only read attributes are made before the first one.
    // Percentage cell widths include padding in browsers.
    percent_cells_border_box(&mut doc);
    // Long paths and IDs in cells may break anywhere, so they fit.
    break_long_words_in_cells(&mut doc);
    doc.resolve(0.0);

    // Cells a mobile layout turns into blocks stack, instead of vanishing.
    if stack_block_cells(&mut doc) > 0 {
        doc.resolve(0.0);
        forget_former_tables(&mut doc);
    }

    // Bullets of right-to-left lists go on the right.
    if rtl_list_markers_inside(&mut doc) > 0 {
        doc.resolve(0.0);
    }

    // Tables wider than their box only because of the column widths they
    // ask for let those widths give way, so they fit instead of bleeding.
    // Text wraps anew in the narrower columns, so it may take another go.
    for _ in 0..3 {
        if relax_overflowing_columns(&mut doc) == 0 {
            break;
        }
        doc.resolve(0.0);
    }
    // Tables whose content needs more room than that let their cells'
    // padding give way too.
    for _ in 0..3 {
        if squeeze_cell_padding(&mut doc) == 0 {
            break;
        }
        doc.resolve(0.0);
    }

    // Scroll areas inside the email cannot scroll in a painted page, so they
    // are expanded to show all of their content.
    if expand && expand_scroll_areas(&mut doc) > 0 {
        doc.resolve(0.0);
    }

    // Columns too narrow for their unbreakable content get widened.
    if widen_squeezed_columns(&mut doc) > 0 {
        doc.resolve(0.0);
    }

    // Lines between rows that Blitz's collapsed borders would lose, and
    // one-sided borders (accent bars) on rounded boxes.
    if separate_collapsed_borders(&mut doc) + square_one_sided_borders(&mut doc) > 0 {
        doc.resolve(0.0);
    }

    Started {
        doc,
        loader,
        options,
    }
}

/// Lays out a [`start`]ed document with whatever downloads arrived, and
/// paints its first strip. (Inline `data:` images arrive while parsing.)
fn finish(started: Started) -> (BaseDocument, Painting, Page) {
    let Started {
        mut doc,
        loader,
        options,
    } = started;
    let scale = options.scale.max(0.5);
    let width = options.width.max(200);
    let physical_width = (width as f32 * scale).round() as u32;
    if options.allow_remote {
        doc.handle_messages();
        doc.resolve(0.0);
    }

    // Content wider than the pane (fixed-width tables, expanded scroll
    // areas): keep the page laid out at the pane width, as a browser would,
    // and paint a wider canvas so the overflow can be scrolled to.
    let mut css_width = physical_width as f32 / scale;
    let natural = natural_width(&doc);
    if natural > width as f32 + 1.0 {
        let root = doc.root_element().id;
        let style = doc
            .root_element()
            .element_data()
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        doc.mutate()
            .set_attribute(root, name, &format!("{style};width:{width}px !important"));
        css_width = ((natural.min(MAX_WIDTH).ceil() * scale).round()) / scale;
    }

    // Size the viewport to the content so the whole message is painted, and
    // lay out once at that size (so percentage heights match the whole
    // message). The layout width is pinned, so the height rarely changes;
    // if it does, the canvas follows once more.
    let mut canvas = Canvas::new(css_width, content_height(&doc), scale);
    doc.set_viewport(canvas.viewport());
    doc.resolve(0.0);
    let measured = Canvas::new(css_width, content_height(&doc), scale);
    if measured.height.abs_diff(canvas.height) > 1 {
        canvas = measured;
        doc.set_viewport(canvas.viewport());
        doc.resolve(0.0);
    }
    if canvas.scale < scale {
        tracing::debug!(
            scale,
            paint_scale = canvas.scale,
            "tall page painted at a lower scale"
        );
    }

    let mut painting = Painting {
        options,
        scale: canvas.scale,
        height: canvas.height,
        next_y: 0,
        // Pictures keep their colours in dark mode.
        pictures: if options.dark {
            picture_rects(&doc, canvas.scale)
        } else {
            Vec::new()
        },
        pane_width: canvas
            .width
            .min((width as f32 * canvas.scale).round() as u32),
        wide: if canvas.width > (width as f32 * canvas.scale).round() as u32 {
            wide_rows(
                &doc,
                width as f32,
                canvas.scale,
                canvas.width,
                canvas.height,
            )
        } else {
            Vec::new()
        },
        strips: Vec::new(),
        selected_rows: None,
    };
    let tiles = paint_strips(&mut doc, &mut painting, 1);
    let page = Page {
        key: 0,
        generation: 0,
        options,
        width: canvas.width,
        height: canvas.height,
        scale: canvas.scale,
        tiles,
        more: painting.more(),
        blocked: loader.blocked.load(Ordering::SeqCst),
        truncated: canvas.truncated,
    };
    (doc, painting, page)
}

/// Paints up to `count` strips from where `painting` got to, by scrolling
/// the document under a strip-sized window.
fn paint_strips(doc: &mut BaseDocument, painting: &mut Painting, count: usize) -> Vec<Strip> {
    let mut tiles = Vec::new();
    while painting.more() && tiles.len() < count {
        let y = painting.next_y;
        // Strips end where wide content starts or stops.
        let (wide, end, w) = match painting.wide.iter().find(|(_, bottom, _)| *bottom > y) {
            Some(&(top, bottom, w)) if top <= y => (true, bottom, w),
            Some(&(top, ..)) => (false, top, painting.pane_width),
            None => (false, painting.height, painting.pane_width),
        };
        let h = TILE_HEIGHT.min(end.min(painting.height) - y);
        doc.set_viewport_scroll(blitz_dom::Point {
            x: 0.0,
            y: f64::from(y) / f64::from(painting.scale),
        });
        let mut pixels = anyrender::render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| blitz_paint::paint_scene(scene, doc, painting.scale as f64, w, h, 0, 0),
            w,
            h,
        );
        if painting.options.dark {
            darken(&mut pixels, w, y, h, &painting.pictures);
        }
        painting.strips.push((y, h, w));
        tiles.push(Strip {
            pixels: Arc::new(pixels),
            width: w,
            height: h,
            wide,
        });
        painting.next_y += h;
    }
    // Link lookups use unscrolled coordinates.
    doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 0.0 });
    tiles
}

/// Makes `overflow: auto/scroll` elements grow to their content. Returns how
/// many were changed. `hidden` and `clip` are left alone: emails use them
/// on purpose (e.g. to hide preheader text).
fn expand_scroll_areas(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use style::values::computed::Overflow;
    let scrolls = |o: Overflow| matches!(o, Overflow::Scroll | Overflow::Auto);
    let targets: Vec<(blitz_traits::node_id::NodeId, bool, bool, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let element = node.element_data()?;
            let styles = node.primary_styles()?;
            let (x, y) = (
                scrolls(styles.clone_overflow_x()),
                scrolls(styles.clone_overflow_y()),
            );
            let tag = AsRef::<str>::as_ref(&element.name.local).to_owned();
            // The root and body scroll the page itself.
            if !(x || y) || tag == "html" || tag == "body" {
                return None;
            }
            Some((
                id,
                x,
                y,
                element
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .to_owned(),
            ))
        })
        .collect();
    if targets.is_empty() {
        return 0;
    }
    // Boxes around a widened scroll area that clip their content (a card
    // with `overflow: hidden` for its rounded corners) would cut off what
    // the scroll area now shows: they let it show too.
    let mut unclip: Vec<(blitz_traits::node_id::NodeId, String)> = Vec::new();
    for (id, x, _, _) in &targets {
        if !x {
            continue;
        }
        let mut parent = doc.get_node(*id).and_then(|n| n.parent);
        while let Some(p) = parent {
            let Some(node) = doc.get_node(p) else { break };
            let clips = node
                .primary_styles()
                .is_some_and(|s| matches!(s.clone_overflow_x(), Overflow::Hidden | Overflow::Clip));
            let tag = node
                .element_data()
                .map(|el| AsRef::<str>::as_ref(&el.name.local).to_owned());
            if clips
                && !matches!(tag.as_deref(), Some("html" | "body"))
                && !unclip.iter().any(|(u, _)| *u == p)
                && !targets.iter().any(|(t, ..)| *t == p)
            {
                let style = node
                    .element_data()
                    .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                unclip.push((p, format!("{style};overflow:visible !important")));
            }
            parent = node.parent;
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &unclip {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    for (id, x, y, style) in &targets {
        let mut css = style.trim().trim_end_matches(';').to_owned();
        if *x {
            css.push_str(";overflow-x:visible !important;max-width:none !important");
        }
        if *y {
            css.push_str(
                ";overflow-y:visible !important;max-height:none !important;height:auto !important",
            );
        }
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, &css);
    }
    drop(mutator);
    tracing::debug!(count = targets.len(), "expanded scroll areas");
    targets.len()
}

/// Responsive emails stack their columns on narrow screens by making table
/// cells blocks (`@media (max-width:660px) { .stack .column {
/// display:block } }`). A browser wraps such cells in an anonymous cell,
/// so they stack; Blitz lays them out at no height, and the email, its
/// sections all in such cells, comes out empty. The tables holding them
/// become blocks throughout (row groups, rows and their other visible
/// cells too), so the columns stack as they would on a phone. Returns how
/// many elements changed.
fn stack_block_cells(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    use style::values::specified::box_::Display;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let display = |doc: &BaseDocument, id: NodeId| -> Option<Display> {
        Some(doc.get_node(id)?.primary_styles()?.get_box().display)
    };
    let table_of = |doc: &BaseDocument, row: NodeId| -> Option<NodeId> {
        let mut up = doc.get_node(row).and_then(|n| n.parent);
        while let Some(p) = up {
            if tag(doc, p).as_deref() == Some("table") {
                return Some(p);
            }
            up = doc.get_node(p).and_then(|n| n.parent);
        }
        None
    };
    // A browser wraps a row's cells that are no longer cells, each run of
    // them, in one anonymous cell. A row of such cells only (two or more)
    // so stacks them, and its table becomes blocks; a lone one, or one
    // beside real cells, keeps to its column and becomes a cell again.
    let mut tables: Vec<NodeId> = Vec::new();
    let mut cells_again: Vec<(NodeId, NodeId)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        if !matches!(tag(doc, id).as_deref(), Some("td" | "th")) {
            continue;
        }
        let Some(shown) = display(doc, id) else {
            continue;
        };
        if shown == Display::TableCell || shown == Display::None {
            continue;
        }
        let Some(row) = node
            .parent
            .filter(|&p| tag(doc, p).as_deref() == Some("tr"))
        else {
            continue;
        };
        let Some(table) = table_of(doc, row) else {
            continue;
        };
        let siblings: Vec<Display> = doc
            .get_node(row)
            .map(|r| {
                r.children
                    .iter()
                    .filter(|&&c| matches!(tag(doc, c).as_deref(), Some("td" | "th")))
                    .filter_map(|&c| display(doc, c))
                    .filter(|&d| d != Display::None)
                    .collect()
            })
            .unwrap_or_default();
        if siblings.len() >= 2 && !siblings.contains(&Display::TableCell) {
            if !tables.contains(&table) {
                tables.push(table);
            }
        } else {
            cells_again.push((id, table));
        }
    }
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for table in tables.iter().copied() {
        // The table and its own row groups, rows and cells (not those of
        // tables inside it), unless hidden.
        let mut stack = vec![table];
        while let Some(id) = stack.pop() {
            let Some(t) = tag(doc, id) else { continue };
            let own = id == table
                || matches!(t.as_str(), "thead" | "tbody" | "tfoot" | "tr" | "td" | "th");
            if !own || display(doc, id) == Some(Display::None) {
                continue;
            }
            let style = doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            // In a table a row's or cell's height is only its least
            // height; a block would keep it and let what is taller spill
            // over what follows (mobile rules like `tr { height: 14px }`).
            let least = (id != table)
                .then(|| doc.get_node(id)?.primary_styles())
                .flatten()
                .and_then(|s| match s.get_position().height.clone() {
                    style::values::computed::Size::LengthPercentage(lp) => {
                        lp.0.to_length().map(|l| l.px())
                    }
                    _ => None,
                })
                .map(|px| format!(";height:auto !important;min-height:{px}px !important"))
                .unwrap_or_default();
            targets.push((id, format!("{style};display:block !important{least}")));
            if !matches!(t.as_str(), "td" | "th")
                && let Some(n) = doc.get_node(id)
            {
                stack.extend(n.children.iter().copied());
            }
        }
    }
    // Cells of a stacked table are blocks like the rest of it.
    for (id, table) in cells_again {
        if tables.contains(&table) {
            continue;
        }
        let style = doc
            .get_node(id)
            .and_then(|n| n.element_data())
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        targets.push((id, format!("{style};display:table-cell !important")));
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(count = targets.len(), "stacked tables with block cells");
    targets.len()
}

/// Blitz keeps the table data (column grid, collapsed borders) of an
/// element laid out as a table once, even after it becomes a block, and
/// paints its collapsed borders from it: with `border-collapse: collapse`,
/// every row of a stacked table got the first cell's lines. Elements that
/// are no longer table roots lose that data. Returns how many did.
fn forget_former_tables(doc: &mut BaseDocument) -> usize {
    use blitz_dom::node::SpecialElementData;
    let stale: Vec<blitz_traits::node_id::NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, node)| {
            !node.flags.is_table_root()
                && node
                    .element_data()
                    .is_some_and(|el| matches!(el.special_data, SpecialElementData::TableRoot(_)))
        })
        .map(|(id, _)| id)
        .collect();
    for &id in &stale {
        if let Some(el) = doc.get_node_mut(id).and_then(|n| n.element_data_mut()) {
            el.special_data = SpecialElementData::None;
        }
    }
    stale.len()
}

/// Blitz always draws `list-style-position: outside` markers to the left
/// of the item, so in a right-to-left list they land off the page or
/// under the text. Such items get `inside` markers, which are part of the
/// first line and follow its direction to the right-hand side, as in a
/// browser (only lines after the first wrap under the marker rather than
/// beside it). Returns how many changed.
fn rtl_list_markers_inside(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use style::computed_values::direction::T as Direction;
    use style::computed_values::list_style_position::T as Position;
    let targets: Vec<(blitz_traits::node_id::NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let el = node.element_data()?;
            let styles = node.primary_styles()?;
            let rtl_outside = styles.get_box().display.is_list_item()
                && styles.clone_direction() == Direction::Rtl
                && styles.clone_list_style_position() == Position::Outside;
            rtl_outside.then(|| {
                let style = el
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                (id, format!("{style};list-style-position:inside !important"))
            })
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
}

/// A table's own cells (not those of tables inside it), each with its
/// row, and how far they reach past the table's box: Blitz lets columns
/// that need more room run past it without counting them in its scroll
/// width.
fn table_cells(
    doc: &BaseDocument,
    table: blitz_traits::node_id::NodeId,
) -> (
    Vec<(blitz_traits::node_id::NodeId, blitz_traits::node_id::NodeId)>,
    f32,
) {
    use blitz_traits::node_id::NodeId;
    let Some(node) = doc.get_node(table) else {
        return (Vec::new(), 0.0);
    };
    let tag = |id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let mut cells = Vec::new();
    let mut right = f32::MIN;
    let mut stack: Vec<(NodeId, Option<NodeId>)> =
        node.children.iter().map(|&c| (c, None)).collect();
    while let Some((id, row)) = stack.pop() {
        match tag(id).as_deref() {
            Some("table") | None => {}
            Some("td" | "th") => {
                if let Some(n) = doc.get_node(id) {
                    right =
                        right.max(n.absolute_position(0.0, 0.0).x + n.final_layout().size.width);
                }
                if let Some(row) = row {
                    cells.push((row, id));
                }
            }
            Some(t) => {
                let row = if t == "tr" { Some(id) } else { row };
                if let Some(n) = doc.get_node(id) {
                    stack.extend(n.children.iter().map(|&c| (c, row)));
                }
            }
        }
    }
    let edge = node.absolute_position(0.0, 0.0).x + node.final_layout().size.width;
    let over = if cells.is_empty() { 0.0 } else { right - edge };
    (cells, over)
}

/// Cell padding never shrinks below this (CSS pixels a side).
const MIN_CELL_PADDING: f32 = 4.0;

/// Tables still wider than their box once asked column widths gave way:
/// their content needs more room than there is (seven columns of words
/// that cannot break). A browser would let them run past their card or
/// scroll them; here the cells' side padding shrinks, all by the same
/// share and not below [`MIN_CELL_PADDING`], just enough to fit. Tables
/// that would not fit even then are left as they are (they scroll
/// sideways): cramped and still too wide is the worst of both. Returns how
/// many cells changed.
fn squeeze_cell_padding(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, n)| {
            n.element_data()
                .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
                && !n.primary_styles().is_some_and(|s| {
                    s.clone_table_layout() == style::computed_values::table_layout::T::Fixed
                })
        })
        .map(|(id, _)| id)
        .collect();
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for table in tables {
        let (cells, over) = table_cells(doc, table);
        if over <= 1.0 {
            continue;
        }
        let padding = |id: NodeId| {
            doc.get_node(id).map_or((0.0, 0.0), |n| {
                let p = n.final_layout().padding;
                (p.left, p.right)
            })
        };
        // The row with the most padding that can give way sets the share.
        let spare = |row: NodeId| -> f32 {
            cells
                .iter()
                .filter(|c| c.0 == row)
                .map(|&(_, id)| {
                    let (l, r) = padding(id);
                    (l - MIN_CELL_PADDING).max(0.0) + (r - MIN_CELL_PADDING).max(0.0)
                })
                .sum()
        };
        let most = cells
            .iter()
            .map(|&(row, _)| spare(row))
            .fold(0.0f32, f32::max);
        if most < over + 1.0 {
            continue;
        }
        let keep = ((most - over - 1.0) / most).clamp(0.0, 1.0);
        for &(_, id) in &cells {
            let (l, r) = padding(id);
            let shrink = |p: f32| {
                if p <= MIN_CELL_PADDING {
                    p
                } else {
                    (MIN_CELL_PADDING + (p - MIN_CELL_PADDING) * keep).floor()
                }
            };
            let (nl, nr) = (shrink(l), shrink(r));
            if nl >= l - 0.5 && nr >= r - 0.5 {
                continue;
            }
            let style = doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            targets.push((
                id,
                format!("{style};padding-left:{nl}px !important;padding-right:{nr}px !important"),
            ));
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(
        count = targets.len(),
        "squeezed padding of overflowing tables"
    );
    targets.len()
}

/// Tables wider than the box holding them, where cells ask for fixed
/// widths (`<th style="width:80px">`). A browser keeps those widths and
/// scrolls the table inside its `overflow-x: auto` wrapper, or lets it run
/// past its card; a painted page can do neither well, so the widest of
/// those widths shrink, down to a common width, until the table fits. Tables
/// that set their own fixed width, or `table-layout: fixed`, are left
/// alone. Returns how many cells changed.
fn relax_overflowing_columns(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    // The width an element asks for in its style or `width` attribute.
    let asked_width = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        let style = el.attr(blitz_dom::local_name!("style")).unwrap_or("");
        style
            .split(';')
            .filter_map(|decl| {
                let (prop, value) = decl.split_once(':')?;
                prop.trim().eq_ignore_ascii_case("width").then(|| {
                    value
                        .trim()
                        .trim_end_matches("!important")
                        .trim()
                        .to_owned()
                })
            })
            .next_back()
            .or_else(|| {
                el.attr(blitz_dom::local_name!("width"))
                    .map(|v| v.trim().to_owned())
            })
    };
    let is_fixed = |v: &str| {
        let v = v.to_ascii_lowercase();
        let number = v.strip_suffix("px").unwrap_or(&v).trim();
        number.parse::<f32>().is_ok_and(|n| n > 0.0)
    };

    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(id, _)| tag(doc, *id).as_deref() == Some("table"))
        .map(|(id, _)| id)
        .collect();
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for table in tables {
        let Some(node) = doc.get_node(table) else {
            continue;
        };
        if asked_width(doc, table).is_some_and(|w| is_fixed(&w))
            || node.primary_styles().is_some_and(|s| {
                s.clone_table_layout() == style::computed_values::table_layout::T::Fixed
            })
        {
            continue;
        }
        // This table's own cells that ask for a fixed width, by row.
        let (own, over) = table_cells(doc, table);
        let cells: Vec<(NodeId, NodeId, f32)> = own
            .into_iter()
            .filter_map(|(row, id)| {
                let w = asked_width(doc, id).filter(|w| is_fixed(w))?;
                let w = w.to_ascii_lowercase();
                let px = w
                    .strip_suffix("px")
                    .unwrap_or(&w)
                    .trim()
                    .parse::<f32>()
                    .ok()?;
                Some((row, id, px))
            })
            .collect();
        // The row asking for the most sets the columns. The widest asks
        // give way first, down to a common width, until the overflow is
        // gone: narrow columns (a count, a date) keep theirs.
        let mut widths: Vec<f32> = Vec::new();
        for &(row, ..) in &cells {
            let w: Vec<f32> = cells.iter().filter(|c| c.0 == row).map(|c| c.2).collect();
            if w.iter().sum::<f32>() > widths.iter().sum::<f32>() {
                widths = w;
            }
        }
        if widths.is_empty() || over <= 1.0 {
            continue;
        }
        let cut = |level: f32| widths.iter().map(|w| (w - level).max(0.0)).sum::<f32>();
        let (mut low, mut high) = (0.0f32, widths.iter().copied().fold(0.0, f32::max));
        for _ in 0..24 {
            let mid = (low + high) / 2.0;
            if cut(mid) > over + 1.0 {
                low = mid;
            } else {
                high = mid;
            }
        }
        let level = low.floor();
        for (_, id, px) in cells {
            if px <= level {
                continue;
            }
            let style = doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            let css = if level >= 1.0 {
                format!("{style};width:{level}px !important")
            } else {
                format!("{style};width:auto !important")
            };
            targets.push((id, css));
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(
        count = targets.len(),
        "relaxed column widths of overflowing tables"
    );
    targets.len()
}

/// Browsers treat a table cell's percentage width as including its padding
/// (`width: 25%` columns add up to the table width); Blitz adds the padding
/// on top, so a row of percentage columns overflows its table. Such cells
/// get `box-sizing: border-box`. Returns how many changed.
fn percent_cells_border_box(doc: &mut BaseDocument) -> usize {
    let is_percent = |v: &str| {
        let v = v.trim().trim_end_matches("!important").trim();
        v.ends_with('%') && v[..v.len() - 1].trim().parse::<f32>().is_ok()
    };
    let targets: Vec<(blitz_traits::node_id::NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let el = node.element_data()?;
            let tag: &str = el.name.local.as_ref();
            if tag != "td" && tag != "th" {
                return None;
            }
            let style = el.attr(blitz_dom::local_name!("style")).unwrap_or("");
            let width_in_style = style.split(';').find_map(|decl| {
                let (prop, value) = decl.split_once(':')?;
                (prop.trim().eq_ignore_ascii_case("width")).then_some(value)
            });
            let percent = match width_in_style {
                Some(value) => is_percent(value),
                None => el
                    .attr(blitz_dom::local_name!("width"))
                    .is_some_and(is_percent),
            };
            percent.then(|| {
                let style = style.trim().trim_end_matches(';');
                (id, format!("{style};box-sizing:border-box"))
            })
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
}

/// Words longer than this (paths, IDs, hashes) may break anywhere in a
/// table cell.
const LONG_WORD: usize = 40;

/// Table cells holding a very long word (a path, a hash) let it break
/// anywhere. In a browser such a table would scroll sideways inside its
/// box; a painted page cannot scroll there, so the word wraps instead.
/// Only those cells: letting every cell break anywhere makes Blitz squeeze
/// some columns down to a letter. Returns how many changed.
fn break_long_words_in_cells(doc: &mut BaseDocument) -> usize {
    let targets: Vec<(blitz_traits::node_id::NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let el = node.element_data()?;
            let tag: &str = el.name.local.as_ref();
            if tag != "td" && tag != "th" {
                return None;
            }
            // Innermost cells only: the style is inherited, and a layout
            // cell holding a whole nested table would pass it on to it.
            fn holds_table(doc: &BaseDocument, id: blitz_traits::node_id::NodeId) -> bool {
                doc.get_node(id).is_some_and(|n| {
                    n.children.iter().any(|&c| {
                        doc.get_node(c)
                            .and_then(|n| n.element_data())
                            .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
                            || holds_table(doc, c)
                    })
                })
            }
            if holds_table(doc, id) {
                return None;
            }
            let long = node
                .text_content()
                .split(|c: char| c.is_whitespace() || c == '-')
                .any(|word| word.chars().count() > LONG_WORD);
            long.then(|| {
                let style = el
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                (id, format!("{style};overflow-wrap:anywhere"))
            })
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
}

/// Table cells whose content overflows them, e.g. `white-space: nowrap`
/// text in a column given `width: 250px`. Browsers widen such columns to
/// fit (a column is never narrower than its content); Blitz keeps the
/// width set on the first row as a fixed track, so the text runs under the
/// next cell. The first-row cell that sets the column gets `width: auto`,
/// which lets the column grow to its content. Returns how many changed.
fn widen_squeezed_columns(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let is_cell = |t: &Option<String>| matches!(t.as_deref(), Some("td" | "th"));
    // (table, left edge) of each cell whose content does not fit.
    let mut squeezed: Vec<(NodeId, f32)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        if !is_cell(&tag(doc, id)) || node.final_layout().scroll_width() <= 1.0 {
            continue;
        }
        let mut parent = node.parent;
        while let Some(p) = parent {
            if tag(doc, p).as_deref() == Some("table") {
                squeezed.push((p, node.absolute_position(0.0, 0.0).x));
                break;
            }
            parent = doc.get_node(p).and_then(|n| n.parent);
        }
    }
    if squeezed.is_empty() {
        return 0;
    }
    squeezed.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    squeezed.dedup_by(|a, b| a.0 == b.0 && (a.1 - b.1).abs() < 1.0);

    // The first row of each table (inside thead/tbody, or directly).
    fn first_row(
        doc: &BaseDocument,
        id: NodeId,
        tag: &dyn Fn(&BaseDocument, NodeId) -> Option<String>,
    ) -> Option<NodeId> {
        for &child in &doc.get_node(id)?.children {
            match tag(doc, child).as_deref() {
                Some("tr") => return Some(child),
                Some("thead" | "tbody" | "tfoot") => {
                    if let Some(row) = first_row(doc, child, tag) {
                        return Some(row);
                    }
                }
                _ => {}
            }
        }
        None
    }
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    let tables: Vec<NodeId> = {
        let mut t: Vec<NodeId> = squeezed.iter().map(|s| s.0).collect();
        t.dedup();
        t
    };
    for table in tables {
        // `table-layout: fixed` keeps its column widths in browsers too.
        let fixed = doc
            .get_node(table)
            .and_then(|n| n.primary_styles())
            .is_some_and(|s| {
                s.clone_table_layout() == style::computed_values::table_layout::T::Fixed
            });
        if fixed {
            continue;
        }
        let Some(row) = first_row(doc, table, &tag) else {
            continue;
        };
        let Some(row_node) = doc.get_node(row) else {
            continue;
        };
        for &cell in &row_node.children {
            if !is_cell(&tag(doc, cell)) {
                continue;
            }
            let Some(node) = doc.get_node(cell) else {
                continue;
            };
            let left = node.absolute_position(0.0, 0.0).x;
            if squeezed
                .iter()
                .any(|&(t, x)| t == table && (x - left).abs() < 1.0)
            {
                let style = node
                    .element_data()
                    .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                targets.push((cell, format!("{style};width:auto !important")));
            }
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(count = targets.len(), "widened squeezed table columns");
    if std::env::var_os("MAIL_RENDER_DEBUG_WIDTH").is_some() {
        eprintln!("squeezed {squeezed:?} widened {}", targets.len());
    }
    targets.len()
}

/// Blitz draws `border-collapse: collapse` as a uniform grid using the
/// first cell's border, so tables with lines only under rows (or on the
/// rows themselves) lose them. Such tables are drawn with separate borders
/// and no spacing instead, which Blitz paints per cell; row borders move
/// onto the row's cells. Uniform grids are left alone. Returns how many
/// tables changed.
fn separate_collapsed_borders(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    use style::computed_values::border_collapse::T as Collapse;
    use style::values::specified::BorderStyle;
    type Au = style::values::computed::Au;

    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    // Widths (px) of the top, right, bottom and left borders, and the
    // bottom border as CSS, of an element.
    let sides = |doc: &BaseDocument, id: NodeId| -> Option<([f32; 4], String, String)> {
        let styles = doc.get_node(id)?.primary_styles()?;
        let b = styles.get_border();
        let width = |w: Au, s: BorderStyle| {
            if matches!(s, BorderStyle::None | BorderStyle::Hidden) {
                0.0
            } else {
                w.to_f32_px()
            }
        };
        let css = |w: Au, s: BorderStyle, c: &style::values::computed::Color| {
            let c = styles.resolve_color(c);
            let srgb = c.to_color_space(style::color::ColorSpace::Srgb);
            let [r, g, bl, a] = *srgb.raw_components();
            format!(
                "{}px {} rgba({},{},{},{})",
                w.to_f32_px(),
                match s {
                    BorderStyle::Dashed => "dashed",
                    BorderStyle::Dotted => "dotted",
                    BorderStyle::Double => "double",
                    _ => "solid",
                },
                (r * 255.0).round(),
                (g * 255.0).round(),
                (bl * 255.0).round(),
                a
            )
        };
        Some((
            [
                width(b.border_top_width.0, b.border_top_style),
                width(b.border_right_width.0, b.border_right_style),
                width(b.border_bottom_width.0, b.border_bottom_style),
                width(b.border_left_width.0, b.border_left_style),
            ],
            css(
                b.border_top_width.0,
                b.border_top_style,
                &b.border_top_color,
            ),
            css(
                b.border_bottom_width.0,
                b.border_bottom_style,
                &b.border_bottom_color,
            ),
        ))
    };
    let collapsed_tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(id, node)| {
            tag(doc, *id).as_deref() == Some("table")
                && node
                    .primary_styles()
                    .is_some_and(|s| s.clone_border_collapse() == Collapse::Collapse)
        })
        .map(|(id, _)| id)
        .collect();

    let mut changes: Vec<(NodeId, String)> = Vec::new();
    let mut tables = 0;
    for table in collapsed_tables {
        // This table's rows and cells (not those of tables inside it).
        let mut rows: Vec<NodeId> = Vec::new();
        let mut stack: Vec<NodeId> = doc
            .get_node(table)
            .map(|n| n.children.iter().copied().collect())
            .unwrap_or_default();
        while let Some(id) = stack.pop() {
            match tag(doc, id).as_deref() {
                Some("tr") => rows.push(id),
                Some("thead" | "tbody" | "tfoot") => {
                    if let Some(n) = doc.get_node(id) {
                        stack.extend(n.children.iter().copied());
                    }
                }
                _ => {}
            }
        }
        let cells = |row: NodeId| -> Vec<NodeId> {
            doc.get_node(row)
                .map(|n| {
                    n.children
                        .iter()
                        .copied()
                        .filter(|&c| matches!(tag(doc, c).as_deref(), Some("td" | "th")))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut first: Option<[f32; 4]> = None;
        let mut uniform = true;
        let mut row_lines: Vec<(NodeId, [f32; 4], String, String)> = Vec::new();
        for &row in &rows {
            if let Some((w, top, bottom)) = sides(doc, row)
                && w.iter().any(|&x| x > 0.0)
            {
                uniform = false;
                row_lines.push((row, w, top, bottom));
            }
            for cell in cells(row) {
                let Some((w, ..)) = sides(doc, cell) else {
                    continue;
                };
                let all_same = w.iter().all(|&x| (x - w[0]).abs() < 0.01);
                if !all_same || first.is_some_and(|f| (f[0] - w[0]).abs() > 0.01) {
                    uniform = false;
                }
                first.get_or_insert(w);
            }
        }
        if uniform {
            continue;
        }
        tables += 1;
        changes.push((
            table,
            "border-collapse:separate !important;border-spacing:0 !important".into(),
        ));
        for (row, w, top, bottom) in row_lines {
            for cell in cells(row) {
                let mut css = String::new();
                if w[0] > 0.0 {
                    css.push_str(&format!("border-top:{top} !important;"));
                }
                if w[2] > 0.0 {
                    css.push_str(&format!("border-bottom:{bottom} !important;"));
                }
                if !css.is_empty() {
                    changes.push((cell, css));
                }
            }
        }
    }
    for (id, css) in changes {
        let current = doc
            .get_node(id)
            .and_then(|n| n.element_data())
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        doc.mutate()
            .set_attribute(id, name, &format!("{current};{css}"));
    }
    tables
}

/// Blitz paints no border on a rounded box whose sides differ, such as
/// `border-left: 4px solid; border-radius: 6px` (an accent bar on a
/// heading). Those boxes lose their rounding instead, which keeps the bar.
/// Returns how many changed.
fn square_one_sided_borders(doc: &mut BaseDocument) -> usize {
    use style::values::specified::BorderStyle;
    let targets: Vec<(blitz_traits::node_id::NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let el = node.element_data()?;
            let styles = node.primary_styles()?;
            let b = styles.get_border();
            let width = |w: style::values::computed::Au, s: BorderStyle| {
                if matches!(s, BorderStyle::None | BorderStyle::Hidden) {
                    0.0
                } else {
                    w.to_f32_px()
                }
            };
            let w = [
                width(b.border_top_width.0, b.border_top_style),
                width(b.border_right_width.0, b.border_right_style),
                width(b.border_bottom_width.0, b.border_bottom_style),
                width(b.border_left_width.0, b.border_left_style),
            ];
            let one_sided =
                w.iter().any(|&x| x > 0.0) && w.iter().any(|&x| (x - w[0]).abs() > 0.01);
            let zero = <style::values::computed::BorderCornerRadius as style::Zero>::zero();
            let rounded = [
                &b.border_top_left_radius,
                &b.border_top_right_radius,
                &b.border_bottom_right_radius,
                &b.border_bottom_left_radius,
            ]
            .iter()
            .any(|r| **r != zero);
            (one_sided && rounded).then(|| {
                let style = el
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                (id, format!("{style};border-radius:0 !important"))
            })
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
}

/// Rectangles (x0, y0, x1, y1, in painted pixels) of images and other
/// pictures, which dark mode leaves untouched.
fn picture_rects(doc: &BaseDocument, scale: f32) -> Vec<(u32, u32, u32, u32)> {
    doc.tree()
        .iter()
        .filter_map(|(_, node)| {
            let el = node.element_data()?;
            let tag: &str = el.name.local.as_ref();
            if !matches!(tag, "img" | "svg" | "video" | "canvas" | "picture") {
                return None;
            }
            let pos = node.absolute_position(0.0, 0.0);
            let size = node.final_layout().size;
            if size.width < 1.0 || size.height < 1.0 {
                return None;
            }
            let px = |v: f32| (v.max(0.0) * scale).round() as u32;
            Some((
                px(pos.x),
                px(pos.y),
                px(pos.x + size.width),
                px(pos.y + size.height),
            ))
        })
        .collect()
}

/// Inverts lightness while keeping hue and saturation, then maps it into a
/// dark range: white paper becomes a dark grey, dark text light grey, and
/// coloured links and buttons stay recognisable. `top` is the tile's first
/// row in the page; pixels inside `skip` rectangles are left alone.
fn darken(pixels: &mut [u8], width: u32, top: u32, height: u32, skip: &[(u32, u32, u32, u32)]) {
    // Lightness inversion in HSL: c' = c + 255 - max - min.
    // Then compress into [FLOOR, FLOOR + RANGE] so the page is not pure black.
    const FLOOR: i32 = 30;
    const RANGE_NUM: i32 = 200;
    let row_skips: Vec<&(u32, u32, u32, u32)> = skip
        .iter()
        .filter(|r| r.3 > top && r.1 < top + height)
        .collect();
    for row in 0..height {
        let y = top + row;
        let spans: Vec<(u32, u32)> = row_skips
            .iter()
            .filter(|r| r.1 <= y && y < r.3)
            .map(|r| (r.0, r.2))
            .collect();
        let line = &mut pixels[(row * width * 4) as usize..((row + 1) * width * 4) as usize];
        for (x, px) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = x as u32;
            if spans.iter().any(|&(a, b)| a <= x && x < b) {
                continue;
            }
            let (r, g, b) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
            let shift = 255 - r.max(g).max(b) - r.min(g).min(b);
            for (c, v) in px[..3].iter_mut().zip([r, g, b]) {
                let inverted = v + shift;
                *c = (FLOOR + inverted * RANGE_NUM / 255).clamp(0, 255) as u8;
            }
        }
    }
}

/// The right edge of the widest laid-out element, in CSS pixels.
/// Sets the text selection (see [`Renderer::select`]) and repaints the
/// rows of painted strips where it was or now is.
fn select(
    doc: &mut BaseDocument,
    painting: &mut Painting,
    span: Option<((f32, f32), (f32, f32))>,
) -> Selection {
    let anchor = span.and_then(|((x, y), _)| text_position_near(doc, x, y));
    match (span, anchor) {
        (Some((_, (x, y))), Some((node, offset))) => {
            doc.set_text_selection(node, offset, node, offset);
            if let Some((node, offset)) = text_position_near(doc, x, y) {
                doc.update_selection_focus(node, offset);
            }
        }
        _ => doc.clear_text_selection(),
    }
    let rows = selected_rows(doc, painting.scale, painting.height);
    let changed = match (painting.selected_rows, rows) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (a, b) => a.or(b),
    };
    painting.selected_rows = rows;
    let mut patches = Vec::new();
    if let Some((from, to)) = changed {
        for (index, &(top, height, width)) in painting.strips.iter().enumerate() {
            let (start, end) = (from.max(top), to.min(top + height));
            if start >= end {
                continue;
            }
            doc.set_viewport_scroll(blitz_dom::Point {
                x: 0.0,
                y: f64::from(start) / f64::from(painting.scale),
            });
            let h = end - start;
            let mut pixels = anyrender::render_to_buffer::<VelloCpuImageRenderer, _>(
                |scene| blitz_paint::paint_scene(scene, doc, painting.scale as f64, width, h, 0, 0),
                width,
                h,
            );
            if painting.options.dark {
                darken(&mut pixels, width, start, h, &painting.pictures);
            }
            patches.push(Patch {
                strip: index,
                top: start - top,
                width,
                height: h,
                pixels,
            });
        }
        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 0.0 });
    }
    Selection {
        text: doc.get_selected_text().filter(|t| !t.trim().is_empty()),
        patches,
    }
}

/// The text position at CSS (x, y), or, past the end of a line, the
/// nearest one to its left (as a drag past the text selects to the end).
fn text_position_near(
    doc: &BaseDocument,
    x: f32,
    y: f32,
) -> Option<(blitz_traits::node_id::NodeId, usize)> {
    const STEP: f32 = 8.0;
    let mut x = x;
    loop {
        if let Some(found) = doc.find_text_position(x, y) {
            return Some(found);
        }
        if x <= 0.0 {
            return None;
        }
        x = (x - STEP).max(0.0);
    }
}

/// Physical rows covered by the boxes of selected text.
fn selected_rows(doc: &BaseDocument, scale: f32, height: u32) -> Option<(u32, u32)> {
    let mut rows: Option<(f32, f32)> = None;
    for (id, _, _) in doc.get_text_selection_ranges() {
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        let top = node.absolute_position(0.0, 0.0).y;
        let bottom = top + node.final_layout().size.height;
        if !(top.is_finite() && bottom.is_finite()) {
            continue;
        }
        rows = Some(rows.map_or((top, bottom), |(a, b)| (a.min(top), b.max(bottom))));
    }
    let (top, bottom) = rows?;
    // A pixel of room for anti-aliased edges.
    let top = (((top * scale).floor() - 1.0).max(0.0) as u32).min(height);
    let bottom = (((bottom * scale).ceil() + 1.0).max(0.0) as u32).min(height);
    (bottom > top).then_some((top, bottom))
}

/// Physical rows holding elements that reach past `pane` (CSS pixels), with
/// how far right they reach, merged when close together so a run of wide
/// tables scrolls as one.
fn wide_rows(
    doc: &BaseDocument,
    pane: f32,
    scale: f32,
    width: u32,
    height: u32,
) -> Vec<(u32, u32, u32)> {
    /// Gaps smaller than this (CSS pixels) between wide stretches are joined.
    const JOIN: f32 = 48.0;
    let mut rows: Vec<(f32, f32, f32)> = doc
        .tree()
        .iter()
        .filter(|(_, node)| node.is_element())
        .filter_map(|(_, node)| {
            let at = node.absolute_position(0.0, 0.0);
            let size = node.final_layout().size;
            let right = at.x + size.width;
            (right > pane + 1.0 && size.height > 0.0).then_some((at.y, at.y + size.height, right))
        })
        .filter(|(top, bottom, right)| top.is_finite() && bottom.is_finite() && right.is_finite())
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f32, f32, f32)> = Vec::new();
    for (top, bottom, right) in rows {
        match merged.last_mut() {
            Some(last) if top <= last.1 + JOIN => {
                last.1 = last.1.max(bottom);
                last.2 = last.2.max(right);
            }
            _ => merged.push((top, bottom, right)),
        }
    }
    merged
        .into_iter()
        .map(|(top, bottom, right)| {
            (
                ((top * scale).floor().max(0.0) as u32).min(height),
                ((bottom * scale).ceil().max(0.0) as u32).min(height),
                ((right * scale).ceil() as u32).clamp(1, width),
            )
        })
        .filter(|(top, bottom, _)| bottom > top)
        .collect()
}

fn natural_width(doc: &BaseDocument) -> f32 {
    if std::env::var_os("MAIL_RENDER_DEBUG_WIDTH").is_some() {
        let mut widest: Vec<(f32, String)> = doc
            .tree()
            .iter()
            .filter_map(|(_, n)| {
                let el = n.element_data()?;
                let right = n.absolute_position(0.0, 0.0).x + n.final_layout().size.width;
                Some((
                    right,
                    format!(
                        "<{}> class={:?} style={:?} h={}",
                        AsRef::<str>::as_ref(&el.name.local),
                        el.attr(blitz_dom::local_name!("class")),
                        el.attr(blitz_dom::local_name!("style"))
                            .map(|s| s.chars().take(80).collect::<String>()),
                        n.final_layout().size.height
                    ),
                ))
            })
            .collect();
        widest.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (w, d) in widest.iter().take(6) {
            eprintln!("{w:.0} {d}");
        }
    }
    doc.tree()
        .iter()
        .filter(|(_, node)| node.is_element())
        .map(|(_, node)| node.absolute_position(0.0, 0.0).x + node.final_layout().size.width)
        .filter(|w| w.is_finite())
        .fold(0.0, f32::max)
}

/// The `href` of the link at CSS position (x, y), if any.
fn link_at(doc: &BaseDocument, x: f32, y: f32) -> Option<String> {
    let hit = doc.hit(x, y)?;
    let mut node = doc.get_node(hit.node_id);
    while let Some(n) = node {
        if let Some(el) = n.element_data()
            && AsRef::<str>::as_ref(&el.name.local) == "a"
            && let Some(href) = el.attr(blitz_dom::local_name!("href"))
        {
            let href = href.trim();
            let lower = href.to_ascii_lowercase();
            if lower.starts_with("https://")
                || lower.starts_with("http://")
                || lower.starts_with("mailto:")
            {
                return Some(href.to_owned());
            }
            return None;
        }
        node = n.parent.and_then(|p| doc.get_node(p));
    }
    None
}

/// The document's only way to the outside world.
struct Loader {
    allow_remote: bool,
    runtime: tokio::runtime::Handle,
    in_flight: Arc<AtomicUsize>,
    started: AtomicUsize,
    blocked: AtomicUsize,
}

impl NetProvider for Loader {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.clone();
        match url.scheme() {
            "data" => match data_url::DataUrl::process(url.as_str())
                .ok()
                .and_then(|d| d.decode_to_vec().ok())
            {
                Some((bytes, _)) => handler.bytes(url.to_string(), Bytes::from(bytes)),
                None => handler.error(url.to_string(), "bad data URL".into()),
            },
            "http" | "https"
                if self.allow_remote
                    && self.started.fetch_add(1, Ordering::SeqCst) < MAX_REMOTE =>
            {
                let Some(client) = mail_core::http::client() else {
                    handler.error(url.to_string(), "no HTTPS client".into());
                    return;
                };
                self.in_flight.fetch_add(1, Ordering::SeqCst);
                let in_flight = self.in_flight.clone();
                self.runtime.spawn(async move {
                    match fetch_limited(&client, url.as_str()).await {
                        Ok(bytes) => handler.bytes(url.to_string(), bytes),
                        Err(e) => handler.error(url.to_string(), e),
                    }
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                });
            }
            _ => {
                self.blocked.fetch_add(1, Ordering::SeqCst);
                handler.error(url.to_string(), "blocked".into());
            }
        }
    }
}

async fn fetch_limited(client: &reqwest::Client, url: &str) -> Result<Bytes, String> {
    let mut response = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(response.status().to_string());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_REMOTE_BYTES {
            return Err("too large".into());
        }
    }
    Ok(Bytes::from(body))
}

/// Fonts asked for first for emoji, so they show in colour: the email's
/// own fonts (Arial and the like) fall back to symbol fonts with plain
/// black glyphs before reaching an emoji font.
const EMOJI_FONTS: &str =
    "'Noto Color Emoji','Apple Color Emoji','Segoe UI Emoji','Twemoji Mozilla',emoji";

/// Wraps emoji in the text of `html` (not in tags, styles or scripts) in a
/// span that asks for [`EMOJI_FONTS`].
fn color_emoji(html: &str) -> String {
    // Characters shown as emoji even without U+FE0F after them.
    fn emoji_by_default(c: char) -> bool {
        let c = c as u32;
        (0x1F000..=0x1FAFF).contains(&c)
            || matches!(
                c,
                0x231A | 0x231B | 0x23E9..=0x23EC | 0x23F0 | 0x23F3 | 0x25FD | 0x25FE
                    | 0x2614 | 0x2615 | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1
                    | 0x26AA | 0x26AB | 0x26BD | 0x26BE | 0x26C4 | 0x26C5 | 0x26CE
                    | 0x26D4 | 0x26EA | 0x26F2 | 0x26F3 | 0x26F5 | 0x26FA | 0x26FD
                    | 0x2705 | 0x270A | 0x270B | 0x2728 | 0x274C | 0x274E
                    | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27B0 | 0x27BF
                    | 0x2B1B | 0x2B1C | 0x2B50 | 0x2B55
            )
    }
    // Symbols that are emoji when U+FE0F follows them (ℹ️, ⚙️, ❤️, ...).
    fn symbol(c: char) -> bool {
        let c = c as u32;
        matches!(c, 0x00A9 | 0x00AE | 0x203C | 0x2049 | 0x2122 | 0x2139 | 0x2194..=0x21AA
            | 0x2300..=0x23FF | 0x24C2 | 0x25AA..=0x25FE | 0x2600..=0x27BF
            | 0x2934 | 0x2935 | 0x2B00..=0x2BFF | 0x3030 | 0x303D | 0x3297 | 0x3299)
            || (u32::from('0')..=u32::from('9')).contains(&c)
            || c == u32::from('#')
            || c == u32::from('*')
    }
    // Parts that continue an emoji: variation selector, joiner, skin
    // tones, keycap, tags.
    fn continues(c: char) -> bool {
        matches!(c as u32, 0xFE0F | 0x200D | 0x1F3FB..=0x1F3FF | 0x20E3 | 0xE0020..=0xE007F)
    }

    let mut out = String::with_capacity(html.len() + 64);
    let chars: Vec<char> = html.chars().collect();
    let lower = html.to_ascii_lowercase();
    let lower: Vec<char> = lower.chars().collect();
    let starts_with = |i: usize, s: &str| {
        s.chars()
            .enumerate()
            .all(|(k, c)| lower.get(i + k) == Some(&c))
    };
    let mut i = 0;
    let mut raw_until: Option<&str> = None;
    while i < chars.len() {
        let c = chars[i];
        if let Some(end) = raw_until {
            if starts_with(i, end) {
                raw_until = None;
            }
            out.push(c);
            i += 1;
            continue;
        }
        if c == '<' {
            if starts_with(i, "<style") {
                raw_until = Some("</style");
            } else if starts_with(i, "<script") {
                raw_until = Some("</script");
            }
            // Copy the tag, quoted attribute values and all.
            let mut quote: Option<char> = None;
            while i < chars.len() {
                let t = chars[i];
                out.push(t);
                i += 1;
                match quote {
                    Some(q) if t == q => quote = None,
                    Some(_) => {}
                    None if t == '"' || t == '\'' => quote = Some(t),
                    None if t == '>' => break,
                    None => {}
                }
            }
            continue;
        }
        let next = chars.get(i + 1).copied();
        let starts = emoji_by_default(c) || (symbol(c) && next == Some('\u{FE0F}'));
        let keycap = symbol(c)
            && c.is_ascii()
            && next == Some('\u{FE0F}')
            && chars.get(i + 2) == Some(&'\u{20E3}');
        if !(starts || keycap) || (c.is_ascii() && !keycap) {
            out.push(c);
            i += 1;
            continue;
        }
        let begin = i;
        i += 1;
        while i < chars.len() {
            let t = chars[i];
            if continues(t) {
                i += 1;
                // After a joiner comes the next part of the sequence.
                if t == '\u{200D}' && i < chars.len() {
                    i += 1;
                }
            } else if (0x1F1E6..=0x1F1FF).contains(&(t as u32))
                && (0x1F1E6..=0x1F1FF).contains(&(chars[i - 1] as u32))
                && i - begin == 1
            {
                // The second letter of a flag.
                i += 1;
            } else {
                break;
            }
        }
        out.push_str("<span style=\"font-family:");
        out.push_str(EMOJI_FONTS);
        out.push_str("\">");
        out.extend(&chars[begin..i]);
        out.push_str("</span>");
    }
    out
}

/// Replaces `cid:` references with `data:` URLs for the message's inline
/// images, so they show without any network access.
pub fn inline_cid_images(html: &str, images: &[(String, String, Vec<u8>)]) -> String {
    use base64::Engine;
    let mut out = html.to_owned();
    for (content_id, mime, data) in images {
        let id = content_id.trim().trim_matches(['<', '>']);
        if id.is_empty() {
            continue;
        }
        let url = format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(data)
        );
        out = out.replace(&format!("cid:{id}"), &url);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(allow_remote: bool) -> Options {
        Options {
            width: 400,
            scale: 1.0,
            allow_remote,
            dark: false,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_slow_image_server_does_not_hold_up_other_messages() {
        // A server that accepts and never answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                held.push(stream);
            }
        });
        let renderer = Renderer::new();
        let slow = renderer.clone();
        let slow = tokio::spawn(async move {
            let html = format!("<p>hi</p><img src=\"http://127.0.0.1:{port}/a.png\">");
            slow.render(1, html, opts(true)).await
        });
        // Give the slow render time to start waiting.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = Instant::now();
        let quick = renderer
            .render(2, "<p>quick</p>".into(), opts(false))
            .await
            .expect("renders");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "waited {:?} behind the slow message",
            started.elapsed()
        );
        assert!(quick.height > 0);
        assert!(!slow.is_finished(), "the slow message is still waiting");
        slow.abort();
    }

    fn pixel(page: &Page, x: u32, y: u32) -> [u8; 4] {
        let mut y = y;
        for strip in &page.tiles {
            if y < strip.height {
                assert!(x < strip.width, "pixel beside a narrow strip");
                let i = ((y * strip.width + x) * 4) as usize;
                return strip.pixels[i..i + 4].try_into().unwrap();
            }
            y -= strip.height;
        }
        panic!("pixel outside the page");
    }

    #[tokio::test]
    async fn renders_css_and_finds_links() {
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0">
            <div style="background:#ff0000;height:100px">x</div>
            <a href="https://example.org/a" style="display:block;height:50px;background:#0000ff">link</a>
            <div style="height:500px"></div></body>"#;
        let page = renderer
            .render_all(7, html.into(), opts(false))
            .await
            .unwrap();
        assert_eq!(page.width, 400);
        assert!(
            page.height >= 650,
            "whole page is painted, got {}",
            page.height
        );
        let red = pixel(&page, 200, 50);
        assert!(
            red[0] > 200 && red[1] < 50 && red[2] < 50,
            "CSS background applied: {red:?}"
        );
        assert_eq!(
            renderer.link_at(7, 200.0, 120.0).await.as_deref(),
            Some("https://example.org/a")
        );
        assert_eq!(renderer.link_at(7, 200.0, 50.0).await, None);
    }

    #[tokio::test]
    async fn wide_layouts_get_their_natural_width() {
        let renderer = Renderer::new();
        let html = r#"<table width="1000" style="width:1000px"><tr><td>wide</td></tr></table>"#;
        let page = renderer
            .render_all(2, html.into(), opts(false))
            .await
            .unwrap();
        assert!(
            page.width >= 1000,
            "laid out wider than the pane, got {}",
            page.width
        );
        let narrow = renderer
            .render_all(3, "<p>short</p>".into(), opts(false))
            .await
            .unwrap();
        assert_eq!(narrow.width, 400);
    }

    #[tokio::test]
    async fn dark_mode_inverts_lightness_but_keeps_images() {
        let renderer = Renderer::new();
        let red = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
        let html = format!(
            r#"<body style="margin:0;background:#ffffff"><div style="height:40px"></div>
               <img src="{red}" style="display:block;width:40px;height:40px"></body>"#
        );
        let options = Options {
            dark: true,
            ..opts(false)
        };
        let page = renderer.render_all(10, html, options).await.unwrap();
        let paper = pixel(&page, 200, 10);
        assert!(
            paper[0] < 60 && paper[1] < 60 && paper[2] < 60,
            "dark paper, got {paper:?}"
        );
        let image = pixel(&page, 20, 60);
        assert!(
            image[0] > 200 && image[1] < 60,
            "image kept red, got {image:?}"
        );
    }

    #[tokio::test]
    async fn lines_under_cells_of_a_collapsed_table_are_drawn() {
        let renderer = Renderer::new();
        let cell = r#"<td style="border-bottom:2px solid #ff0000;height:20px;padding:0"></td>"#;
        let html = format!(
            r#"<body style="margin:0"><table style="width:100%;border-collapse:collapse"><tr>{cell}{cell}</tr><tr>{cell}{cell}</tr></table></body>"#
        );
        let page = renderer.render_all(20, html, opts(false)).await.unwrap();
        let red = |y: u32| pixel(&page, 100, y)[..3] == [255, 0, 0];
        assert!((18..24).any(red), "line under the first row");
        assert!((40..46).any(red), "line under the second row");
    }

    #[tokio::test]
    async fn accent_bars_on_rounded_boxes_are_drawn() {
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0"><div style="border-left:6px solid #0000ff;border-radius:8px;background:#eeeeee;height:40px"></div></body>"#;
        let page = renderer
            .render_all(21, html.into(), opts(false))
            .await
            .unwrap();
        assert_eq!(pixel(&page, 2, 20)[..3], [0, 0, 255], "the bar shows");
    }

    #[tokio::test]
    async fn dragging_selects_text_and_repaints_it() {
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0;font-size:20px">
            <div style="height:200px"></div>
            <h1 style="margin:0;font-size:30px">Heading here</h1>
            <p style="margin:0">A paragraph of words to select.</p></body>"#;
        let page = renderer
            .render_all(24, html.into(), opts(false))
            .await
            .unwrap();
        let selection = renderer
            .select(24, page.generation, Some(((2.0, 210.0), (390.0, 248.0))))
            .await
            .unwrap();
        let text = selection.text.expect("text is selected");
        assert!(text.contains("Heading here"), "{text:?}");
        assert!(text.contains("A paragraph"), "{text:?}");
        let patch = selection
            .patches
            .first()
            .expect("the selection is repainted");
        assert!(
            patch.top >= 190 && patch.top <= 205,
            "only its rows: {}",
            patch.top
        );
        let highlighted = patch
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[2] > p[0].saturating_add(40))
            .count();
        assert!(highlighted > 100, "a highlight is painted");
        let cleared = renderer.select(24, page.generation, None).await.unwrap();
        assert!(cleared.text.is_none());
        assert!(!cleared.patches.is_empty(), "the highlight is painted away");
    }

    #[tokio::test]
    async fn only_wide_content_is_painted_wider_than_the_pane() {
        // A wide table between text: the text stays at the pane's width and
        // only the table's stretch is painted wider (to scroll on its own).
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0">
            <p style="height:300px;margin:0">text</p>
            <table style="width:900px;height:100px;background:#00ff00"><tr><td>wide</td></tr></table>
            <p style="height:300px;margin:0">more text</p></body>"#;
        let page = renderer
            .render_all(23, html.into(), opts(false))
            .await
            .unwrap();
        let shape: Vec<(u32, bool)> = page.tiles.iter().map(|s| (s.width, s.wide)).collect();
        assert_eq!(shape, [(400, false), (900, true), (400, false)]);
        assert!(
            page.tiles[1].height >= 100,
            "the whole table is in the wide strip"
        );
        assert_eq!(
            pixel(&page, 850, 350)[..3],
            [0, 255, 0],
            "the table's far end"
        );
    }

    #[tokio::test]
    async fn long_words_in_table_cells_break_to_fit() {
        // In a browser this table would scroll sideways inside its box; a
        // painted page cannot, so the word breaks instead.
        let renderer = Renderer::new();
        let word = "x".repeat(200);
        let html = format!(
            r#"<body style="margin:0"><table style="width:100%"><tr><td>{word}</td><td style="background:#00ff00;width:40px;height:20px"></td></tr></table></body>"#
        );
        let page = renderer.render_all(22, html, opts(false)).await.unwrap();
        assert_eq!(page.width, 400, "no overflow");
        assert_eq!(
            pixel(&page, 385, 10)[..3],
            [0, 255, 0],
            "the last column shows"
        );
    }

    #[test]
    fn emoji_ask_for_a_colour_font() {
        let html = r#"<p title="📦">ℹ️ Run 📦 ⚙ 2 #1 👍🏽 🇩🇪</p><style>.x{content:"📦"}</style>"#;
        let out = color_emoji(html);
        let wrapped = |e: &str| out.contains(&format!("{EMOJI_FONTS}\">{e}</span>"));
        assert!(wrapped("ℹ️"), "a symbol with U+FE0F: {out}");
        assert!(wrapped("📦"));
        assert!(wrapped("👍🏽"), "with its skin tone");
        assert!(wrapped("🇩🇪"), "a flag stays whole");
        assert!(
            out.contains(" ⚙ 2 #1 "),
            "plain symbols and digits stay text"
        );
        assert!(out.starts_with(r#"<p title="📦">"#), "attributes untouched");
        assert!(
            out.ends_with(r#"<style>.x{content:"📦"}</style>"#),
            "styles untouched"
        );
    }

    #[tokio::test]
    async fn body_margin_attributes_win_over_our_defaults() {
        // Old newsletters drop the page margin with attributes; our 16px
        // default must not put it back.
        let renderer = Renderer::new();
        let html = r#"<body leftmargin="0" topmargin="0"><div style="background:#00ff00;height:20px"></div></body>"#;
        let page = renderer
            .render_all(13, html.into(), opts(false))
            .await
            .unwrap();
        assert_eq!(
            pixel(&page, 2, 2)[..3],
            [0, 255, 0],
            "no margin at the top left"
        );
    }

    #[tokio::test]
    async fn columns_a_mobile_layout_turns_into_blocks_stack() {
        // Responsive emails make cells blocks on narrow screens; Blitz drew
        // such cells at no height, so their content (here the two coloured
        // columns, in a real email all of it) went missing.
        let renderer = Renderer::new();
        let cell = |bg: &str| {
            format!(
                r#"<td width="50%" style="display:block;width:100%;height:30px;background:{bg}"></td>"#
            )
        };
        let html = format!(
            r#"<body style="margin:0"><table width="100%"><tr><td><table width="640" style="width:100%"><tr>{}{}</tr></table></td></tr></table></body>"#,
            cell("#00ff00"),
            cell("#ff0000")
        );
        let page = renderer.render_all(19, html, opts(false)).await.unwrap();
        let column = |rgb: [u8; 3]| (0..page.height).find(|&y| pixel(&page, 200, y)[..3] == rgb);
        let (Some(green), Some(red)) = (column([0, 255, 0]), column([255, 0, 0])) else {
            panic!("both columns are drawn");
        };
        assert!(red >= green + 25, "stacked: green at {green}, red at {red}");
    }

    #[tokio::test]
    async fn stacked_collapsed_tables_keep_only_their_own_lines() {
        // A collapsed table with one red line on top: once stacked (a row
        // of block cells), every row got that line.
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0"><table style="width:100%;border-collapse:collapse">
            <tr><td style="border-top:2px solid #ff0000;height:30px"></td></tr>
            <tr><td style="display:block;height:30px"></td><td style="display:block;height:30px"></td></tr>
            <tr><td style="height:30px"></td></tr>
            <tr><td style="height:30px"></td></tr></table></body>"#;
        let page = renderer
            .render_all(20, html.into(), opts(false))
            .await
            .unwrap();
        let red = (0..page.height)
            .filter(|&y| {
                let p = pixel(&page, 200, y);
                p[0] > 200 && p[1] < 80 && p[2] < 80
            })
            .count();
        assert!((1..=4).contains(&red), "one line, {red} red rows");
    }

    #[tokio::test]
    async fn stacked_rows_grow_with_their_content() {
        // Mobile rules give rows a small height, which in a table only sets
        // the least: once stacked, a 40px green box spilled over the red
        // row under it.
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0"><style>tr{height:10px !important}</style>
            <table width="100%"><tr><td style="display:block"><div style="height:40px;background:#00ff00"></div></td><td style="display:block"></td></tr>
            <tr><td><div style="height:20px;background:#ff0000"></div></td></tr></table></body>"#;
        let page = renderer
            .render_all(21, html.into(), opts(false))
            .await
            .unwrap();
        let green = (0..page.height)
            .filter(|&y| pixel(&page, 200, y)[..3] == [0, 255, 0])
            .count();
        assert!(green >= 38, "the green box shows whole: {green} rows");
    }

    #[tokio::test]
    async fn a_block_cell_beside_cells_keeps_its_column() {
        // As in a browser (Jira's logo cell): one block cell next to a real
        // cell stays beside it, rather than stacking under it.
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0"><table width="100%" cellspacing="0" cellpadding="0"><tr>
            <td><div style="height:30px;background:#ff0000"></div></td>
            <td style="display:block;width:100px"><div style="height:30px;background:#00ff00"></div></td>
            </tr></table></body>"#;
        let page = renderer
            .render_all(22, html.into(), opts(false))
            .await
            .unwrap();
        assert_eq!(
            pixel(&page, 100, 10)[..3],
            [255, 0, 0],
            "text cell on the left"
        );
        assert_eq!(
            pixel(&page, 350, 10)[..3],
            [0, 255, 0],
            "block cell beside it"
        );
    }

    #[tokio::test]
    async fn padding_gives_way_when_that_makes_a_table_fit() {
        // Five unbreakable 64px boxes with 12px padding a side need 440px
        // in a 400px pane; with the padding cut they fit.
        let renderer = Renderer::new();
        let cell =
            r#"<td style="padding:8px 12px"><div style="width:64px;height:10px"></div></td>"#;
        let html = format!(
            r#"<body style="margin:0"><table style="width:100%;border-collapse:collapse"><tr>{}</tr></table></body>"#,
            cell.repeat(5)
        );
        let page = renderer.render_all(17, html, opts(false)).await.unwrap();
        assert_eq!(page.width, 400, "fits the pane");
    }

    #[tokio::test]
    async fn tables_padding_cannot_fit_are_left_alone() {
        // Five 90px boxes need 450px even with no padding: the table keeps
        // its padding and scrolls sideways, as before.
        let renderer = Renderer::new();
        let cell =
            r#"<td style="padding:8px 12px"><div style="width:90px;height:10px"></div></td>"#;
        let html = format!(
            r#"<body style="margin:0"><table style="width:100%;border-collapse:collapse"><tr>{}</tr></table></body>"#,
            cell.repeat(5)
        );
        let page = renderer.render_all(18, html, opts(false)).await.unwrap();
        assert!(page.width >= 5 * (90 + 24), "padding kept: {}", page.width);
    }

    #[tokio::test]
    async fn bullets_of_right_to_left_lists_are_on_the_right() {
        // Only the bullet is green (it takes the item's colour; the text is
        // black). Blitz would draw it left of the item, off the page.
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0"><ul dir="rtl" style="margin:0;font-size:40px"><li style="color:#00ff00"><span style="color:#000000">نص</span></li></ul></body>"#;
        let page = renderer
            .render_all(16, html.into(), opts(false))
            .await
            .unwrap();
        let green = |x: u32, y: u32| {
            let p = pixel(&page, x, y);
            p[1] > 200 && p[0] < 100 && p[2] < 100
        };
        let found: Vec<u32> = (0..page.height)
            .flat_map(|y| (0..page.width).filter(move |&x| green(x, y)))
            .collect();
        assert!(!found.is_empty(), "the bullet is drawn");
        assert!(
            found.iter().all(|&x| x > page.width / 2),
            "on the right-hand side"
        );
    }

    #[tokio::test]
    async fn xhtml_templates_are_parsed_as_html() {
        // Many email templates carry an XHTML doctype but unclosed <br>s.
        // Parsed as XML, lines after a <br> go missing: the page must come
        // out the same as without the doctype.
        let renderer = Renderer::new();
        let body =
            r#"<body style="margin:0"><div>&copy;one<br>two<br>three</div><br>four</body></html>"#;
        let xhtml = format!(
            r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd"><html xmlns="http://www.w3.org/1999/xhtml">{body}"#
        );
        let plain = format!("<html>{body}");
        let xhtml = renderer.render_all(14, xhtml, opts(false)).await.unwrap();
        let plain = renderer.render_all(15, plain, opts(false)).await.unwrap();
        assert_eq!(xhtml.height, plain.height, "every line is there");
    }

    #[tokio::test]
    async fn columns_asking_too_much_shrink_to_fit() {
        // Cells asking for 80px each make this table wider than its box; a
        // browser would scroll it inside the wrapper. Here the asked widths
        // give way, so it fits instead of running past its card.
        let renderer = Renderer::new();
        let th = r#"<th style="width:80px;padding:10px 12px">Count</th>"#.repeat(5);
        let td = r#"<td style="padding:10px 12px">1</td>"#.repeat(5);
        let html = format!(
            r#"<body style="margin:0"><div style="overflow-x:auto"><table style="width:100%;border-collapse:collapse"><tr><th>Operator group</th>{th}</tr><tr><td>DPRegressionOperator</td>{td}</tr></table></div></body>"#
        );
        let page = renderer.render_all(12, html, opts(false)).await.unwrap();
        assert_eq!(page.width, 400, "no overflow");
        assert!(
            page.tiles.iter().all(|t| !t.wide),
            "nothing scrolls sideways"
        );
    }

    #[tokio::test]
    async fn percentage_columns_fit_their_table() {
        // Four 25% cells with padding fill the table exactly, as in browsers.
        let renderer = Renderer::new();
        let cell = |bg: &str| {
            format!(r#"<td style="width:25%;padding:8px 12px;background:{bg};height:30px"></td>"#)
        };
        let html = format!(
            r#"<body style="margin:0"><table style="width:100%;table-layout:fixed;border-collapse:collapse"><tr>{}{}{}{}</tr></table></body>"#,
            cell("#ffffff"),
            cell("#ffffff"),
            cell("#ffffff"),
            cell("#00ff00")
        );
        let page = renderer.render_all(11, html, opts(false)).await.unwrap();
        assert_eq!(page.width, 400, "no overflow");
        assert_eq!(
            pixel(&page, 395, 15)[..3],
            [0, 255, 0],
            "last column reaches the edge"
        );
        assert_ne!(pixel(&page, 290, 15)[..3], [0, 255, 0], "and starts at 75%");
    }

    #[tokio::test]
    async fn columns_grow_to_fit_unbreakable_text() {
        // A browser widens the 100px column to fit the nowrap text; the
        // green cell must start after it rather than cover it.
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0"><table style="border-collapse:collapse">
            <tr><th style="width:100px;padding:0">Query</th><th>Value</th></tr>
            <tr><td style="white-space:nowrap;padding:0;height:40px">MMMMMMMMMMMMMMMMMMMM</td>
            <td style="background:#00ff00;width:50px"></td></tr></table></body>"#;
        let page = renderer
            .render_all(9, html.into(), opts(false))
            .await
            .unwrap();
        let green = |x| pixel(&page, x, 50)[..3] == [0, 255, 0];
        assert!(!green(150), "text column was not widened");
        assert!((150..page.width).any(green), "value cell is still painted");
    }

    #[tokio::test]
    async fn long_pages_are_painted_to_the_bottom() {
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0"><div style="height:30000px;background:#ffffff"></div>
            <div style="height:200px;background:#00ff00"></div></body>"#;
        let page = renderer
            .render_all(4, html.into(), opts(false))
            .await
            .unwrap();
        assert!(!page.truncated);
        assert!(page.height >= 30_200, "full height, got {}", page.height);
        assert!(page.tiles.len() > 7, "painted in strips");
        let green = pixel(&page, 100, 30_100);
        assert!(
            green[1] > 200 && green[0] < 50,
            "content at the very bottom is painted: {green:?}"
        );
    }

    #[tokio::test]
    async fn long_pages_show_their_first_strip_first() {
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0"><div style="height:20000px"></div></body>"#;
        let page = renderer.render(6, html.into(), opts(false)).await.unwrap();
        assert_eq!(page.tiles.len(), 1, "only the first strip is painted");
        assert!(page.more);
        let mut tiles = page.tiles.len();
        loop {
            let strips = renderer.paint_more(6, page.generation).await.unwrap();
            tiles += strips.tiles.len();
            if !strips.more {
                break;
            }
        }
        let painted: u32 = tiles as u32 * TILE_HEIGHT;
        assert!(painted >= page.height, "all strips arrive");
        // A render replaced by a newer one is not painted on.
        let again = renderer.render(6, html.into(), opts(false)).await.unwrap();
        assert!(again.generation > page.generation);
        assert_eq!(
            renderer.paint_more(6, page.generation).await.unwrap_err(),
            CANCELLED
        );
    }

    #[tokio::test]
    async fn many_long_pages_on_screen_all_finish() {
        let renderer = Renderer::new();
        let keys: Vec<u64> = (100..108).collect();
        renderer.retain(keys.clone());
        let html = r#"<body style="margin:0"><div style="height:9000px"></div></body>"#;
        let mut pages = Vec::new();
        for &key in &keys {
            pages.push(
                renderer
                    .render(key, html.into(), opts(false))
                    .await
                    .unwrap(),
            );
        }
        assert!(pages.len() > KEEP_DOCUMENTS);
        for page in pages {
            let strips = renderer.paint_more(page.key, page.generation).await;
            assert!(strips.is_ok(), "page {} was evicted", page.key);
        }
    }

    #[tokio::test]
    async fn messages_no_longer_shown_are_not_rendered() {
        let renderer = Renderer::new();
        renderer.retain([1]);
        let gone = renderer.render(2, "<p>old</p>".into(), opts(false));
        let shown = renderer.render(1, "<p>new</p>".into(), opts(false));
        let (gone, shown) = tokio::join!(gone, shown);
        assert_eq!(gone.unwrap_err(), CANCELLED);
        assert!(shown.is_ok());
        assert_eq!(renderer.paint_more(2, 1).await.unwrap_err(), CANCELLED);
    }

    #[tokio::test]
    async fn scroll_areas_are_expanded() {
        let renderer = Renderer::new();
        let html = r#"<body style="margin:0">
            <div style="height:100px;overflow:auto"><div style="height:500px"></div>
              <div style="height:100px;background:#00ff00"></div></div>
            <div style="max-height:0;overflow:hidden">preheader</div></body>"#;
        let page = renderer
            .render_all(5, html.into(), opts(false))
            .await
            .unwrap();
        assert!(
            page.height >= 600,
            "scroll box grew to its content, got {}",
            page.height
        );
        let green = pixel(&page, 100, 550);
        assert!(
            green[1] > 200 && green[0] < 50,
            "hidden part of the scroll box is painted: {green:?}"
        );
        assert!(
            page.height < 640,
            "overflow:hidden preheader stays hidden, got {}",
            page.height
        );
    }

    #[tokio::test]
    async fn remote_images_are_blocked_by_default() {
        let renderer = Renderer::new();
        let html = r#"<img src="https://tracker.invalid/pixel.gif" width="1" height="1">
                      <img src="https://cdn.invalid/logo.png">"#;
        let page = renderer
            .render_all(1, html.into(), opts(false))
            .await
            .unwrap();
        assert_eq!(page.blocked, 2);
    }

    #[test]
    fn inlines_cid_images() {
        let html = r#"<img src="cid:logo@x">"#;
        let out = inline_cid_images(
            html,
            &[("<logo@x>".into(), "image/png".into(), vec![1, 2, 3])],
        );
        assert_eq!(out, r#"<img src="data:image/png;base64,AQID">"#);
    }
}
