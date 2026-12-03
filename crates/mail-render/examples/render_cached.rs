//! Developer tool: renders cached HTML emails and prints timings and sizes
//! (no content). Optionally writes the N-th page as raw RGBA for inspection.
//! `cargo run --release -p mail-render --example render_cached [index out.rgba]`
#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dump = args
        .get(1)
        .and_then(|i| i.parse::<usize>().ok())
        .zip(args.get(2).cloned());
    if let Ok(path) = std::env::var("HTML_FILE") {
        let html = std::fs::read_to_string(path).unwrap();
        let width = std::env::var("WIDTH")
            .ok()
            .and_then(|w| w.parse().ok())
            .unwrap_or(700);
        let options = mail_render::Options {
            width,
            scale: 1.0,
            allow_remote: false,
            dark: std::env::var_os("DARK").is_some(),
        };
        let page = mail_render::Renderer::new()
            .render_all(0, html, options)
            .await
            .unwrap();
        println!("{}x{}", page.width, page.height);
        if let Some((_, path)) = &dump {
            std::fs::write(path, padded(&page)).unwrap();
        }
        return;
    }
    let conn = rusqlite::Connection::open(mail_core::service::default_db_path()).unwrap();
    let mut stmt = conn
        .prepare(&match std::env::var("ONLY_ID")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
        {
            Some(id) => format!("SELECT message_id, raw FROM bodies WHERE message_id = {id}"),
            None => {
                format!(
                    "SELECT message_id, raw FROM bodies ORDER BY message_id DESC LIMIT {}",
                    std::env::var("LIMIT").unwrap_or_else(|_| "2000".into())
                )
            }
        })
        .unwrap();
    let rows: Vec<(i64, Vec<u8>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let renderer = mail_render::Renderer::new();
    let (mut ok, mut failed, mut total_ms, mut total_first_ms) = (0u128, 0, 0u128, 0u128);
    let mut index = 0;
    for (id, raw) in rows {
        let body = mail_core::parse::body(id, &raw);
        let Some(html) = body.html else { continue };
        let started = std::time::Instant::now();
        let options = mail_render::Options {
            width: std::env::var("WIDTH")
                .ok()
                .and_then(|w| w.parse().ok())
                .unwrap_or(700),
            scale: 1.0,
            allow_remote: false,
            dark: std::env::var_os("DARK").is_some(),
        };
        // Time to the first strip (what shows first), then to the whole page.
        let first = renderer.render(id as u64, html, options).await;
        let first_ms = started.elapsed().as_millis();
        let all = match first {
            Ok(mut page) => {
                while page.more {
                    match renderer.paint_more(id as u64, page.generation).await {
                        Ok(strips) => {
                            page.tiles.extend(strips.tiles);
                            page.more = strips.more;
                        }
                        Err(e) => {
                            println!("#{index:2} id={id:5} paint FAILED: {e}");
                            break;
                        }
                    }
                }
                Ok(page)
            }
            Err(e) => Err(e),
        };
        match all {
            Ok(page) => {
                let ms = started.elapsed().as_millis();
                total_first_ms += first_ms;
                total_ms += ms;
                ok += 1;
                // FNV-1a over the pixels: compares output across changes.
                let sum = page
                    .tiles
                    .iter()
                    .flat_map(|t| t.pixels.iter())
                    .fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| {
                        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
                    });
                println!(
                    "#{index:2} id={id:5} {}x{} blocked={} truncated={} sum={sum:016x} first={first_ms} {ms} ms",
                    page.width, page.height, page.blocked, page.truncated
                );
                if let Some((n, path)) = &dump
                    && *n == index
                {
                    std::fs::write(path, padded(&page)).unwrap();
                    println!("wrote {path} ({}x{})", page.width, page.height);
                }
            }
            Err(e) => {
                failed += 1;
                println!("#{index:2} id={id:5} FAILED: {e}");
            }
        }
        index += 1;
    }
    println!(
        "rendered {ok}, failed {failed}, average {} ms, first strip {} ms",
        total_ms.checked_div(ok).unwrap_or(0),
        total_first_ms.checked_div(ok).unwrap_or(0)
    );
}

/// The page's strips as one `page.width`-wide RGBA image (narrow strips
/// padded with grey, to show where wide stretches start and stop).
fn padded(page: &mail_render::Page) -> Vec<u8> {
    let mut out = Vec::new();
    for strip in &page.tiles {
        for row in strip.pixels.chunks_exact(strip.width as usize * 4) {
            out.extend_from_slice(row);
            for _ in strip.width..page.width {
                out.extend_from_slice(&[128, 128, 128, 255]);
            }
        }
    }
    out
}
