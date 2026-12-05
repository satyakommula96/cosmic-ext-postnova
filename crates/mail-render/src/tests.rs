// SPDX-License-Identifier: GPL-3.0-only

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
    let cell = r#"<td style="padding:8px 12px"><div style="width:64px;height:10px"></div></td>"#;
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
    let cell = r#"<td style="padding:8px 12px"><div style="width:90px;height:10px"></div></td>"#;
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

#[tokio::test]
async fn inline_flex_titles_wrap_within_the_pane() {
    // Jira sets its issue title link `display: inline-flex`; Blitz kept it
    // on one line, as wide as the words, and the page scrolled sideways.
    let renderer = Renderer::new();
    let title = "word ".repeat(40);
    let html = format!(
        r#"<body style="margin:0"><div><a href="https://example.com" style="display:inline-flex;font-size:20px">{title}</a></div></body>"#
    );
    let page = renderer.render_all(30, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "the title wraps");
}

#[tokio::test(flavor = "multi_thread")]
async fn identifiers_in_tables_too_wide_wrap_at_their_punctuation() {
    // Two 30-character identifiers in monospace need about 580px; they
    // wrap at their `_` and `.`, and copied text has them whole.
    let renderer = Renderer::new();
    let cell = |text: &str| format!(r#"<td style="font:16px monospace">{text}</td>"#);
    let html = format!(
        r#"<body style="margin:0"><table style="width:100%"><tr>{}{}</tr></table></body>"#,
        cell("release_functional_gke.config"),
        cell("tpcds001tb_parquet_decimal.v2")
    );
    let page = renderer.render_all(31, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "no overflow");
    let selection = renderer
        .select(31, page.generation, Some(((2.0, 8.0), (300.0, 30.0))))
        .await
        .unwrap();
    let text = selection.text.expect("text is selected");
    assert!(text.contains("release_functional_gke.config"), "{text:?}");
    assert!(!text.contains(tables::BREAK), "{text:?}");
}

#[tokio::test]
async fn commit_hashes_in_tables_too_wide_break() {
    // 40 hex digits have nowhere to break; in a table that cannot fit
    // otherwise they break anywhere.
    let renderer = Renderer::new();
    let hash = "97f701ddb82c09f0dc7e90707d6b8489d0d8c252";
    let html = format!(
        r#"<body style="margin:0"><table style="width:100%"><tr><td style="font:16px monospace">{hash}</td><td style="font:16px monospace">{hash}</td></tr></table></body>"#
    );
    let page = renderer.render_all(32, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "no overflow");
}

#[tokio::test(flavor = "multi_thread")]
async fn text_cut_short_by_its_box_ends_in_an_ellipsis() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><span style="display:inline-block;width:150px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">Quarterly_financial_report_final_version.xlsx</span></body>"#;
    let page = renderer
        .render_all(33, html.into(), opts(false))
        .await
        .unwrap();
    let selection = renderer
        .select(33, page.generation, Some(((2.0, 9.0), (148.0, 10.0))))
        .await
        .unwrap();
    let text = selection.text.expect("text is selected");
    assert!(text.trim_end().ends_with('…'), "{text:?}");
    assert!(text.starts_with("Quarterly_fin"), "{text:?}");
}

#[test]
fn identifiers_get_places_to_break_after_their_punctuation() {
    let b = tables::BREAK;
    assert_eq!(
        tables::with_break_points("see release_functional_gke", 12).as_deref(),
        Some(format!("see release_{b}functional_{b}gke").as_str())
    );
    assert_eq!(
        tables::with_break_points("manual__2026", 12).as_deref(),
        Some(format!("manual__{b}2026").as_str()),
        "once after a run"
    );
    assert_eq!(
        tables::with_break_points("59.279 a_b", 12),
        None,
        "short words stay"
    );
    assert_eq!(
        tables::with_break_points("-6.615580883130165E9", 12),
        None,
        "nor numbers"
    );
    assert_eq!(
        tables::with_break_points("trailing_ dot.", 3),
        None,
        "not at a word's end"
    );
}

#[tokio::test]
async fn blocked_images_darken_with_the_page() {
    // A remote image not loaded showed the white page under it, as a
    // bright box in dark mode.
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0;background:#ffffff">
        <img src="https://example.com/logo.png" style="display:block;width:60px;height:60px"></body>"#;
    let options = Options {
        dark: true,
        ..opts(false)
    };
    let page = renderer.render_all(34, html.into(), options).await.unwrap();
    let spot = pixel(&page, 30, 30);
    assert!(
        spot[0] < 60 && spot[1] < 60 && spot[2] < 60,
        "dark, got {spot:?}"
    );
}
