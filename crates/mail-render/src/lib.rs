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
const BASE_STYLE: &str = "<style>html{background:#ffffff;color:#1f1f1f;font-family:sans-serif}body{margin:16px;overflow-wrap:break-word}</style>";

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

/// One painted strip: RGBA pixels, `Page::width` wide, and its height.
pub type Strip = (Arc<Vec<u8>>, u32);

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
    width: u32,
    height: u32,
    /// Top of the next strip to paint (physical pixels).
    next_y: u32,
    /// Pictures that dark mode leaves alone.
    pictures: Vec<(u32, u32, u32, u32)>,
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
        .position(|j| matches!(j, Job::LinkAt { .. }))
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
    let mut generations = 0u64;
    let is_live = |key: u64| {
        live.lock()
            .map(|l| l.as_ref().is_none_or(|keys| keys.contains(&key)))
            .unwrap_or(true)
    };

    loop {
        if queue.is_empty() {
            match rx.recv() {
                Ok(job) => queue.push_back(job),
                Err(_) => break,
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
                let started = Instant::now();
                let attempt = |expand: bool| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        render(&html, options, runtime.handle(), expand)
                    }))
                };
                // If a render crashes, try once more without expanding scroll
                // areas before giving up on the message.
                let result = attempt(true)
                    .or_else(|_| {
                        tracing::warn!("render crashed; retrying without scroll-area expansion");
                        attempt(false)
                    })
                    .map_err(|_| "the renderer crashed on this message".to_string());
                let result = match result {
                    Ok((doc, painting, mut page)) => {
                        generations += 1;
                        page.key = key;
                        page.generation = generations;
                        documents.retain(|k| k.key != key);
                        documents.push_back(Kept {
                            key,
                            generation: generations,
                            doc,
                            painting,
                        });
                        evict(&mut documents, &is_live);
                        tracing::debug!(
                            width = page.width,
                            height = page.height,
                            blocked = page.blocked,
                            more = page.more,
                            ms = started.elapsed().as_millis() as u64,
                            "rendered email"
                        );
                        Ok(page)
                    }
                    Err(e) => {
                        tracing::warn!("render failed: {e}");
                        Err(e)
                    }
                };
                let _ = reply.send(result);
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

fn render(
    html: &str,
    options: Options,
    runtime: &tokio::runtime::Handle,
    expand: bool,
) -> (BaseDocument, Painting, Page) {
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
        ..Default::default()
    };
    let source = format!("{BASE_STYLE}{html}");
    let mut doc = HtmlDocument::from_html(&source, config).into_inner();

    // Each layout pass costs as much as the first on long emails, so fixes
    // that only read attributes are made before the first one.
    // Percentage cell widths include padding in browsers.
    percent_cells_border_box(&mut doc);
    doc.resolve(0.0);

    // Scroll areas inside the email cannot scroll in a painted page, so they
    // are expanded to show all of their content.
    if expand && expand_scroll_areas(&mut doc) > 0 {
        doc.resolve(0.0);
    }

    // Columns too narrow for their unbreakable content get widened.
    if widen_squeezed_columns(&mut doc) > 0 {
        doc.resolve(0.0);
    }

    // Let allowed downloads arrive before painting. (Inline `data:` images
    // arrive while parsing, and every layout pass takes them in.)
    if options.allow_remote {
        let deadline = Instant::now() + REMOTE_WAIT;
        while loader.in_flight.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(40));
            doc.handle_messages();
        }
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
        width: canvas.width,
        height: canvas.height,
        next_y: 0,
        // Pictures keep their colours in dark mode.
        pictures: if options.dark {
            picture_rects(&doc, canvas.scale)
        } else {
            Vec::new()
        },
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
        let h = TILE_HEIGHT.min(painting.height - y);
        doc.set_viewport_scroll(blitz_dom::Point {
            x: 0.0,
            y: f64::from(y) / f64::from(painting.scale),
        });
        let mut pixels = anyrender::render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| {
                blitz_paint::paint_scene(scene, doc, painting.scale as f64, painting.width, h, 0, 0)
            },
            painting.width,
            h,
        );
        if painting.options.dark {
            darken(&mut pixels, painting.width, y, h, &painting.pictures);
        }
        tiles.push((Arc::new(pixels), h));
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
    let mut mutator = doc.mutate();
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

    fn pixel(page: &Page, x: u32, y: u32) -> [u8; 4] {
        let mut y = y;
        for (tile, h) in &page.tiles {
            if y < *h {
                let i = ((y * page.width + x) * 4) as usize;
                return tile[i..i + 4].try_into().unwrap();
            }
            y -= h;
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
