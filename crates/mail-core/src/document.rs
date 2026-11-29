// SPDX-License-Identifier: GPL-3.0-only

//! Turns an email body into simple styled blocks the UI draws with native
//! widgets: paragraphs, headings, lists, quotes, rules and image
//! placeholders, with bold/italic/code/link spans.
//!
//! This is deliberately not a browser: layout CSS is ignored, scripts and
//! styles are dropped, hidden preheaders and tracking pixels are skipped,
//! and remote images are never fetched.

use ego_tree::NodeRef;
use scraper::{Html, Node};

/// Nesting deeper than this is flattened (defends against hostile HTML).
const MAX_DEPTH: usize = 200;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub mono: bool,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockKind {
    Paragraph,
    Heading(u8),
    ListItem { depth: u8, marker: String },
    Preformatted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Text {
        kind: BlockKind,
        quote: u8,
        spans: Vec<Span>,
    },
    Rule,
    Image {
        alt: String,
        quote: u8,
    },
}

impl Block {
    /// The plain text of the block (for tests and copying).
    pub fn text(&self) -> String {
        match self {
            Block::Text { spans, .. } => spans.iter().map(|s| s.text.as_str()).collect(),
            Block::Rule => "---".into(),
            Block::Image { alt, .. } => format!("[{alt}]"),
        }
    }
}

#[derive(Clone, Default)]
struct Style {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    mono: bool,
    link: Option<String>,
}

struct Walker {
    blocks: Vec<Block>,
    spans: Vec<Span>,
    kind: BlockKind,
    quote: u8,
    pre: bool,
    /// (ordered, next number) per open list.
    lists: Vec<(bool, u32)>,
}

impl Walker {
    fn new() -> Self {
        Self {
            blocks: vec![],
            spans: vec![],
            kind: BlockKind::Paragraph,
            quote: 0,
            pre: false,
            lists: vec![],
        }
    }

    /// Ends the current block, if it has any visible text.
    fn flush(&mut self) {
        let mut spans = std::mem::take(&mut self.spans);
        if !self.pre {
            if let Some(last) = spans.last_mut() {
                last.text.truncate(last.text.trim_end().len());
            }
            spans.retain(|s| !s.text.is_empty());
        }
        if spans.iter().any(|s| !s.text.trim().is_empty()) {
            let kind = std::mem::replace(&mut self.kind, BlockKind::Paragraph);
            self.blocks.push(Block::Text {
                kind,
                quote: self.quote,
                spans,
            });
        } else if !matches!(self.kind, BlockKind::ListItem { .. }) {
            self.kind = BlockKind::Paragraph;
        }
    }

    fn text(&mut self, raw: &str, style: &Style) {
        let text = if self.pre {
            raw.to_owned()
        } else {
            let mut out = String::with_capacity(raw.len());
            let at_start = self
                .spans
                .last()
                .is_none_or(|s| s.text.ends_with([' ', '\n']));
            let mut space = raw.starts_with(char::is_whitespace) && !at_start;
            for word in raw.split_whitespace() {
                if space {
                    out.push(' ');
                }
                out.push_str(word);
                space = true;
            }
            if raw.ends_with(char::is_whitespace) && !out.is_empty() {
                out.push(' ');
            }
            if out.is_empty() && space {
                out.push(' ');
            }
            out
        };
        if text.is_empty() {
            return;
        }
        match self.spans.last_mut() {
            Some(last) if same_style(last, style) => last.text.push_str(&text),
            _ => self.spans.push(Span {
                text,
                bold: style.bold,
                italic: style.italic,
                underline: style.underline,
                strike: style.strike,
                mono: style.mono,
                link: style.link.clone(),
            }),
        }
    }

    fn walk(&mut self, node: NodeRef<'_, Node>, style: &Style, depth: usize) {
        match node.value() {
            Node::Text(t) => self.text(t, style),
            Node::Element(el) => {
                let name = el.name();
                if matches!(
                    name,
                    "head"
                        | "style"
                        | "script"
                        | "title"
                        | "meta"
                        | "noscript"
                        | "template"
                        | "svg"
                ) || el.attr("hidden").is_some()
                    || el.attr("style").is_some_and(is_hidden)
                    || el.attr("aria-hidden") == Some("true") && name != "img"
                {
                    return;
                }
                let mut style = style.clone();
                match name {
                    "b" | "strong" => style.bold = true,
                    "i" | "em" | "cite" => style.italic = true,
                    "u" | "ins" => style.underline = true,
                    "s" | "strike" | "del" => style.strike = true,
                    "code" | "tt" | "kbd" | "samp" => style.mono = true,
                    "th" => style.bold = true,
                    "a" => style.link = el.attr("href").and_then(safe_link),
                    _ => {}
                }
                if el
                    .attr("style")
                    .is_some_and(|s| css_has(s, "font-weight", &["bold", "700", "800", "900"]))
                {
                    style.bold = true;
                }
                if el
                    .attr("style")
                    .is_some_and(|s| css_has(s, "font-style", &["italic"]))
                {
                    style.italic = true;
                }

                match name {
                    "br" => {
                        if self.pre {
                            self.text("\n", &style);
                        } else if let Some(last) = self.spans.last_mut() {
                            last.text.truncate(last.text.trim_end_matches(' ').len());
                            last.text.push('\n');
                        }
                        return;
                    }
                    "hr" => {
                        self.flush();
                        self.blocks.push(Block::Rule);
                        return;
                    }
                    "img" => {
                        self.image(el);
                        return;
                    }
                    _ => {}
                }

                let block = is_block(name);
                if block {
                    self.flush();
                }
                let (old_quote, old_pre) = (self.quote, self.pre);
                match name {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        self.kind = BlockKind::Heading(name[1..].parse().unwrap_or(4));
                    }
                    "blockquote" => self.quote = self.quote.saturating_add(1),
                    "pre" => {
                        self.pre = true;
                        self.kind = BlockKind::Preformatted;
                        style.mono = true;
                    }
                    "ul" => self.lists.push((false, 1)),
                    "ol" => {
                        let start = el.attr("start").and_then(|s| s.parse().ok()).unwrap_or(1);
                        self.lists.push((true, start));
                    }
                    "li" => {
                        let depth = self.lists.len().max(1) as u8;
                        let marker = match self.lists.last_mut() {
                            Some((true, n)) => {
                                *n += 1;
                                format!("{}.", *n - 1)
                            }
                            _ => "•".into(),
                        };
                        self.kind = BlockKind::ListItem { depth, marker };
                    }
                    _ => {}
                }

                if depth < MAX_DEPTH {
                    for child in node.children() {
                        self.walk(child, &style, depth + 1);
                    }
                }

                // Table cells sit side by side; keep a gap between them.
                if matches!(name, "td" | "th") && !self.spans.is_empty() {
                    self.text(" ", &style);
                }
                if block {
                    self.flush();
                }
                if matches!(name, "ul" | "ol") {
                    self.lists.pop();
                }
                self.quote = old_quote;
                self.pre = old_pre;
            }
            _ => {
                if depth < MAX_DEPTH {
                    for child in node.children() {
                        self.walk(child, style, depth + 1);
                    }
                }
            }
        }
    }

    fn image(&mut self, el: &scraper::node::Element) {
        let dim = |a: &str| {
            el.attr(a)
                .and_then(|v| v.trim_end_matches("px").trim().parse::<u32>().ok())
        };
        // Tracking pixels and spacers.
        if dim("width").is_some_and(|w| w <= 3) || dim("height").is_some_and(|h| h <= 3) {
            return;
        }
        let alt = el.attr("alt").unwrap_or("").trim();
        if alt.is_empty() {
            return;
        }
        self.flush();
        self.blocks.push(Block::Image {
            alt: alt.to_owned(),
            quote: self.quote,
        });
    }
}

fn same_style(span: &Span, style: &Style) -> bool {
    span.bold == style.bold
        && span.italic == style.italic
        && span.underline == style.underline
        && span.strike == style.strike
        && span.mono == style.mono
        && span.link == style.link
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "main"
            | "aside"
            | "nav"
            | "table"
            | "tbody"
            | "thead"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "caption"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "blockquote"
            | "pre"
            | "center"
            | "address"
            | "figure"
            | "figcaption"
            | "form"
            | "fieldset"
            | "body"
            | "html"
    )
}

/// Inline styles that hide content, as used for email preheaders.
fn is_hidden(style: &str) -> bool {
    // Not `font-size:0`: layout cells use it to remove the gaps between
    // inline blocks and reset the size on their content.
    let s: String = style
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let decls: Vec<&str> = s.split(';').collect();
    let has = |d: &str| decls.contains(&d);
    has("display:none")
        || has("visibility:hidden")
        || has("opacity:0")
        || ((has("max-height:0") || has("max-height:0px")) && has("overflow:hidden"))
}

fn css_has(style: &str, property: &str, values: &[&str]) -> bool {
    style.split(';').any(|decl| {
        let Some((k, v)) = decl.split_once(':') else {
            return false;
        };
        k.trim().eq_ignore_ascii_case(property)
            && values.iter().any(|want| {
                v.trim()
                    .trim_end_matches("!important")
                    .trim()
                    .eq_ignore_ascii_case(want)
            })
    })
}

/// Only web and mail links are clickable.
fn safe_link(href: &str) -> Option<String> {
    let href = href.trim();
    let lower = href.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:"))
        .then(|| href.to_owned())
}

/// Converts an HTML body.
pub fn from_html(html: &str) -> Vec<Block> {
    let doc = Html::parse_document(html);
    let mut walker = Walker::new();
    walker.walk(doc.tree.root(), &Style::default(), 0);
    walker.flush();
    walker.blocks
}

/// Converts a plain-text body: blank lines separate paragraphs, `>` lines
/// are quotes and web addresses become links.
pub fn from_plain(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut para: Vec<(u8, &str)> = Vec::new();
    let flush = |para: &mut Vec<(u8, &str)>, blocks: &mut Vec<Block>| {
        if para.is_empty() {
            return;
        }
        let quote = para[0].0;
        let joined = para.iter().map(|(_, l)| *l).collect::<Vec<_>>().join("\n");
        blocks.push(Block::Text {
            kind: BlockKind::Paragraph,
            quote,
            spans: linkify(&joined),
        });
        para.clear();
    };
    for line in text.lines() {
        let mut rest = line;
        let mut quote = 0u8;
        while let Some(r) = rest.trim_start().strip_prefix('>') {
            quote = quote.saturating_add(1);
            rest = r.strip_prefix(' ').unwrap_or(r);
        }
        if rest.trim().is_empty() || para.first().is_some_and(|(q, _)| *q != quote) {
            flush(&mut para, &mut blocks);
        }
        if !rest.trim().is_empty() {
            para.push((quote, rest.trim_end()));
        }
    }
    flush(&mut para, &mut blocks);
    blocks
}

fn linkify(text: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(pos) = rest
        .find("http://")
        .into_iter()
        .chain(rest.find("https://"))
        .min()
    {
        plain.push_str(&rest[..pos]);
        let url_len = rest[pos..]
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"'))
            .unwrap_or(rest.len() - pos);
        let url = rest[pos..pos + url_len].trim_end_matches(['.', ',', ')', ';', ':', '!', '?']);
        if !plain.is_empty() {
            spans.push(Span {
                text: std::mem::take(&mut plain),
                ..Default::default()
            });
        }
        spans.push(Span {
            text: url.to_owned(),
            link: Some(url.to_owned()),
            ..Default::default()
        });
        rest = &rest[pos + url.len()..];
    }
    plain.push_str(rest);
    if !plain.is_empty() {
        spans.push(Span {
            text: plain,
            ..Default::default()
        });
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(blocks: &[Block]) -> Vec<String> {
        blocks.iter().map(Block::text).collect()
    }

    #[test]
    fn paragraphs_headings_and_inline_styles() {
        let blocks = from_html(
            "<html><head><style>p{color:red}</style><title>x</title></head><body>
             <h1>Hello   there</h1>
             <p>Some <b>bold</b> and <a href='https://example.org/x'>a link</a>.</p>
             <div>Second<br>line</div></body></html>",
        );
        assert_eq!(
            texts(&blocks),
            ["Hello there", "Some bold and a link.", "Second\nline"]
        );
        let Block::Text { kind, .. } = &blocks[0] else {
            panic!()
        };
        assert_eq!(*kind, BlockKind::Heading(1));
        let Block::Text { spans, .. } = &blocks[1] else {
            panic!()
        };
        assert!(spans.iter().any(|s| s.bold && s.text == "bold"));
        assert!(
            spans
                .iter()
                .any(|s| s.link.as_deref() == Some("https://example.org/x") && s.text == "a link")
        );
    }

    #[test]
    fn hides_preheaders_scripts_and_tracking_pixels() {
        let blocks = from_html(
            r#"<div style="display:none;max-height:0">Preheader junk</div>
               <script>alert(1)</script>
               <img src="https://t.example/p.gif" width="1" height="1" alt="pixel">
               <img src="https://cdn.example/logo.png" alt="Company logo">
               <p>Visible</p>"#,
        );
        assert_eq!(texts(&blocks), ["[Company logo]", "Visible"]);
    }

    #[test]
    fn lists_quotes_tables_and_rules() {
        let blocks = from_html(
            "<ol><li>One</li><li>Two</li></ol><ul><li>Dot</li></ul>
             <blockquote><p>Quoted</p></blockquote><hr>
             <table><tr><td>Name</td><td>Ada</td></tr></table>",
        );
        assert_eq!(
            texts(&blocks),
            ["One", "Two", "Dot", "Quoted", "---", "Name", "Ada"]
        );
        let markers: Vec<_> = blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text {
                    kind: BlockKind::ListItem { marker, .. },
                    ..
                } => Some(marker.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(markers, ["1.", "2.", "•"]);
        assert!(matches!(blocks[3], Block::Text { quote: 1, .. }));
    }

    #[test]
    fn font_size_zero_layout_cells_stay_visible() {
        let blocks = from_html(
            r#"<table><tr><td style="direction:ltr;font-size:0;padding:0 32px">
                 <div style="font-size:14px">Your account summary</div>
               </td></tr></table>
               <span style="display: none; font-size: 1px; opacity: 0">preheader</span>"#,
        );
        assert_eq!(texts(&blocks), ["Your account summary"]);
    }

    #[test]
    fn unsafe_links_are_not_clickable() {
        let blocks =
            from_html("<a href='javascript:alert(1)'>x</a><a href=' https://ok.example '>y</a>");
        let Block::Text { spans, .. } = &blocks[0] else {
            panic!()
        };
        assert_eq!(spans[0].link, None);
        assert_eq!(spans[1].link.as_deref(), Some("https://ok.example"));
    }

    #[test]
    fn plain_text_quotes_and_links() {
        let blocks = from_plain("Hi,\nsee https://example.org/a.\n\n> earlier\n> reply\nThanks");
        assert_eq!(
            texts(&blocks),
            [
                "Hi,\nsee https://example.org/a.",
                "earlier\nreply",
                "Thanks"
            ]
        );
        let Block::Text { spans, .. } = &blocks[0] else {
            panic!()
        };
        assert_eq!(spans[1].link.as_deref(), Some("https://example.org/a"));
        assert!(matches!(blocks[1], Block::Text { quote: 1, .. }));
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        let html = "<div>".repeat(5000) + "deep" + &"</div>".repeat(5000);
        let _ = from_html(&html);
    }
}

/// The reply without its quoted history, if the HTML has any: Gmail's
/// `gmail_quote`, Thunderbird/Apple `blockquote type="cite"` with the
/// `moz-cite-prefix` line, Outlook's `divRplyFwdMsg` block and everything
/// after it, and Yahoo's `yahoo_quoted`. `None` when nothing was quoted.
pub fn strip_quoted_html(html: &str) -> Option<String> {
    let mut doc = Html::parse_document(html);
    let mut remove = Vec::new();
    for node in doc.tree.nodes() {
        let Node::Element(el) = node.value() else {
            continue;
        };
        let classes: Vec<&str> = el.attr("class").unwrap_or("").split_whitespace().collect();
        let id = el.attr("id").unwrap_or("");
        let quoted = classes
            .iter()
            .any(|c| matches!(*c, "gmail_quote" | "moz-cite-prefix" | "yahoo_quoted"))
            || (el.name() == "blockquote"
                && el
                    .attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("cite")));
        if quoted {
            remove.push(node.id());
        }
        // Outlook: the header block, everything after it, and the rule before it.
        if id == "divRplyFwdMsg" || id == "appendonsend" {
            remove.push(node.id());
            let mut next = node.next_sibling();
            while let Some(n) = next {
                remove.push(n.id());
                next = n.next_sibling();
            }
            if let Some(prev) = node.prev_siblings().find(|n| n.value().is_element())
                && matches!(prev.value(), Node::Element(e) if e.name() == "hr")
            {
                remove.push(prev.id());
            }
        }
    }
    if remove.is_empty() {
        return None;
    }
    for id in remove {
        if let Some(mut node) = doc.tree.get_mut(id) {
            node.detach();
        }
    }
    Some(doc.html())
}

#[cfg(test)]
mod quote_tests {
    use super::*;

    fn text(html: &str) -> String {
        from_html(html)
            .iter()
            .map(Block::text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn strips_common_reply_formats() {
        let gmail = r#"<div>Debian12 passes.</div><div class="gmail_quote"><div class="gmail_attr">On Thu, Ada wrote:</div><blockquote>old</blockquote></div>"#;
        let t = text(&strip_quoted_html(gmail).unwrap());
        assert!(t.contains("Debian12 passes.") && !t.contains("old") && !t.contains("wrote"));

        let thunderbird = r#"<p>Yes.</p><div class="moz-cite-prefix">On Mon, Bob wrote:</div><blockquote type="cite">earlier</blockquote>"#;
        let t = text(&strip_quoted_html(thunderbird).unwrap());
        assert!(t.contains("Yes.") && !t.contains("earlier") && !t.contains("wrote"));

        let outlook = r#"<div><p>Approved.</p><hr><div id="divRplyFwdMsg"><b>From:</b> Bob</div><div>Please approve</div></div>"#;
        let t = text(&strip_quoted_html(outlook).unwrap());
        assert!(t.contains("Approved.") && !t.contains("Please approve") && !t.contains("From:"));
    }

    #[test]
    fn leaves_unquoted_mail_alone() {
        assert!(
            strip_quoted_html(
                "<p>Just a note.</p><blockquote>a real quote in the text</blockquote>"
            )
            .is_none()
        );
    }
}
