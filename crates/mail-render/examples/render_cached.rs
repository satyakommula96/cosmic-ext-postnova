//! Developer tool: renders cached HTML emails and prints timings and sizes
//! (no content). Optionally writes the N-th page as raw RGBA for inspection.
//! `cargo run --release -p mail-render --example render_cached [index out.rgba]`
//!
//! `ONLY_IDS=1,2,3` renders just those messages; `PNG_DIR=dir` writes each
//! page there as `<id>.png`. `just render-diff` uses both.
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
        .prepare(&match std::env::var("ONLY_IDS")
            .or_else(|_| std::env::var("ONLY_ID"))
            .ok()
            .map(|v| {
                v.split(',')
                    .filter_map(|id| id.trim().parse::<i64>().ok())
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .filter(|ids| !ids.is_empty())
        {
            Some(ids) => format!(
                "SELECT message_id, raw FROM bodies WHERE message_id IN ({ids}) ORDER BY message_id DESC"
            ),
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
                if let Ok(dir) = std::env::var("PNG_DIR") {
                    std::fs::create_dir_all(&dir).unwrap();
                    let png = png(page.width, page.height, &padded(&page));
                    std::fs::write(std::path::Path::new(&dir).join(format!("{id}.png")), png)
                        .unwrap();
                }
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

/// An RGBA image as a PNG, with stored (uncompressed) deflate blocks: no
/// image library needed, so this harness builds against older trees too.
fn png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    // Each row starts with filter type 0 (none).
    let row = width as usize * 4;
    let mut raw = Vec::with_capacity((row + 1) * height as usize);
    for line in rgba.chunks_exact(row) {
        raw.push(0);
        raw.extend_from_slice(line);
    }
    // zlib: header, stored blocks of up to 65535 bytes, Adler-32.
    let mut zlib = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65_535).peekable();
    while let Some(block) = blocks.next() {
        zlib.push(u8::from(blocks.peek().is_none()));
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    out
}
