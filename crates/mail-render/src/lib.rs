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

mod boxes;
mod dark;
mod html;
mod net;
mod page;
mod selection;
mod tables;
mod worker;

use boxes::*;
use dark::*;
use html::color_emoji;
pub use html::inline_cid_images;
use net::*;
use page::*;
use selection::*;
use tables::*;
use worker::*;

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

/// Cell padding never shrinks below this (CSS pixels a side).
const MIN_CELL_PADDING: f32 = 4.0;

/// Words longer than this (paths, IDs, hashes) may break anywhere in a
/// table cell.
const LONG_WORD: usize = 40;

/// Fonts asked for first for emoji, so they show in colour: the email's
/// own fonts (Arial and the like) fall back to symbol fonts with plain
/// black glyphs before reaching an emoji font.
const EMOJI_FONTS: &str =
    "'Noto Color Emoji','Apple Color Emoji','Segoe UI Emoji','Twemoji Mozilla',emoji";

#[cfg(test)]
mod tests;
