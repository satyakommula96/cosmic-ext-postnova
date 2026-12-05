// SPDX-License-Identifier: GPL-3.0-only

//! Building a document from an email, laying it out with the fix-ups of
//! [`crate::tables`] and [`crate::boxes`], and painting it in strips.

use super::*;

/// Blitz's default sheet and ours, parsed once. As user-agent sheets they
/// rank below everything the email says, its old attributes included
/// (`<body leftmargin="0">`), as a browser's own defaults do.
pub(crate) fn base_stylesheets() -> Vec<blitz_dom::UserAgentStylesheet> {
    use blitz_dom::UserAgentStylesheet;
    static SHEET: std::sync::LazyLock<UserAgentStylesheet> =
        std::sync::LazyLock::new(|| UserAgentStylesheet::parse(BASE_STYLE));
    vec![UserAgentStylesheet::default_sheet(), SHEET.clone()]
}

/// Height of the laid-out content (CSS pixels).
pub(crate) fn content_height(doc: &BaseDocument) -> f32 {
    let layout = doc.root_element().final_layout();
    layout.size.height.max(layout.scroll_height())
}

/// The canvas a page is painted on.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Canvas {
    pub(crate) scale: f32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) truncated: bool,
}

impl Canvas {
    /// Paints all of `content` (CSS height) at `css_width`, at `scale` or
    /// lower when the page would use too much memory.
    pub(crate) fn new(css_width: f32, content: f32, scale: f32) -> Self {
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

    pub(crate) fn viewport(&self) -> Viewport {
        Viewport::new(self.width, self.height, self.scale, ColorScheme::Light)
    }
}

/// A document parsed and laid out once, its remote images (if allowed)
/// still downloading.
pub(crate) struct Started {
    pub(crate) doc: BaseDocument,
    pub(crate) loader: Arc<Loader>,
    pub(crate) options: Options,
}

impl Started {
    /// Allowed downloads still on their way.
    pub(crate) fn waiting(&self) -> bool {
        self.loader.in_flight.load(Ordering::SeqCst) > 0
    }
}

/// [`start`] and [`finish`] in one go, waiting for downloads here.
pub(crate) fn render(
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
pub(crate) fn shared_fonts() -> blitz_dom::FontContext {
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
pub(crate) fn start(
    html: &str,
    options: Options,
    runtime: &tokio::runtime::Handle,
    expand: bool,
) -> Started {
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

    // Inline flex boxes stop at their container's width, as in a browser.
    if fit_inline_boxes(&mut doc) > 0 {
        doc.resolve(0.0);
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

    // Identifiers and paths in tables that still do not fit wrap at their
    // `_`, `.` and `/`.
    if break_identifiers_in_overflowing_tables(&mut doc) > 0 {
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

    // Text cut short by its box ends in "…", once the boxes have their
    // final widths.
    if ellipsize_overflowing_text(&mut doc) > 0 {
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
pub(crate) fn finish(started: Started) -> (BaseDocument, Painting, Page) {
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
pub(crate) fn paint_strips(
    doc: &mut BaseDocument,
    painting: &mut Painting,
    count: usize,
) -> Vec<Strip> {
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

/// Physical rows holding elements that reach past `pane` (CSS pixels), with
/// how far right they reach, merged when close together so a run of wide
/// tables scrolls as one.
pub(crate) fn wide_rows(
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

/// The right edge of the widest laid-out element, in CSS pixels.
pub(crate) fn natural_width(doc: &BaseDocument) -> f32 {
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
