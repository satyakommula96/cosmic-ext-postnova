// SPDX-License-Identifier: GPL-3.0-only

//! Made-up emails shaped like the real ones that once rendered wrong (see
//! the comment at the top of each), rendered at two pane widths. Each must
//! fit the pane and keep all of its content: the text from its first line
//! to its last can be selected, along with what else it must show.
//!
//! The checks do not compare pixels, so they hold whatever fonts the
//! machine has.

use mail_render::{Options, Renderer};

/// Each fixture, with text it must show besides its first and last line.
const FIXTURES: &[(&str, &str, &[&str])] = &[
    (
        "tracker-notification",
        include_str!("fixtures/tracker-notification.html"),
        &["View work item", "CAST_INVALID_INPUT"],
    ),
    (
        "responsive-columns",
        include_str!("fixtures/responsive-columns.html"),
        &[
            "Left column",
            "Right column",
            "See what changed",
            "Thanks for reading",
        ],
    ),
    (
        "report-tables",
        include_str!("fixtures/report-tables.html"),
        // Copied whole, without the places to break that were added.
        &[
            "tpcds001tb_parquet_p_decimal_v2",
            "97f701ddb82c09f0dc7e90707d6b8489d0d8c252",
        ],
    ),
    (
        "drive-chips",
        include_str!("fixtures/drive-chips.html"),
        &["Quarterly_financial", "…", "IMG_0065.jpeg"],
    ),
    (
        "rtl-list",
        include_str!("fixtures/rtl-list.html"),
        &["البند الأول"],
    ),
    (
        "xhtml-template",
        include_str!("fixtures/xhtml-template.html"),
        &["It will arrive in three days.", "Questions?"],
    ),
];

const WIDTHS: [u32; 2] = [560, 700];

#[tokio::test(flavor = "multi_thread")]
async fn fixtures_fit_the_pane_and_keep_their_content() {
    let renderer = Renderer::new();
    let mut failures = Vec::new();
    for (i, (name, html, expected)) in FIXTURES.iter().enumerate() {
        for (j, width) in WIDTHS.into_iter().enumerate() {
            let key = (i * WIDTHS.len() + j) as u64;
            let options = Options {
                width,
                scale: 1.0,
                allow_remote: false,
                dark: false,
            };
            let page = match renderer.render_all(key, html.to_string(), options).await {
                Ok(page) => page,
                Err(e) => {
                    failures.push(format!("{name} at {width}: did not render: {e}"));
                    continue;
                }
            };
            if page.width > width {
                failures.push(format!(
                    "{name} at {width}: {}px wide, wider than the pane",
                    page.width
                ));
            }
            // Each fixture starts and ends with a line flush left: from the
            // first to past the end of the last.
            let all = ((2.0, 8.0), (width as f32 - 2.0, page.height as f32 - 6.0));
            let text = renderer
                .select(key, page.generation, Some(all))
                .await
                .ok()
                .and_then(|s| s.text)
                .unwrap_or_default();
            for wanted in ["Start of email", "End of email"].iter().chain(*expected) {
                if !text.contains(wanted) {
                    failures.push(format!("{name} at {width}: {wanted:?} missing"));
                }
            }
            if text.contains('\u{200B}') {
                failures.push(format!(
                    "{name} at {width}: copied text has zero-width spaces"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
