// SPDX-License-Identifier: GPL-3.0-only

//! Sender logos, shown in place of initials when the user turns them on.
//!
//! The icon comes straight from the sender's own website
//! (`apple-touch-icon.png`, else `favicon.ico`); no third-party icon
//! service is asked. Downloading still tells that website your IP address,
//! which is why it is off by default. Personal mail providers (gmail.com
//! and the like) are skipped: their logo says nothing about the sender.
//! Results are cached on disk, including misses, which are retried after
//! a week.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// Logos are stored and shown at this size (pixels, square).
pub const SIZE: u32 = 64;
const MAX_BYTES: usize = 1024 * 1024;
const RETRY_MISSES_AFTER: Duration = Duration::from_secs(7 * 24 * 3600);

/// Domains whose mail comes from individuals, not organisations.
const PERSONAL: &[&str] = &[
    "gmail.com",
    "googlemail.com",
    "outlook.com",
    "hotmail.com",
    "live.com",
    "msn.com",
    "yahoo.com",
    "ymail.com",
    "icloud.com",
    "me.com",
    "mac.com",
    "aol.com",
    "proton.me",
    "protonmail.com",
    "pm.me",
    "gmx.com",
    "gmx.de",
    "gmx.net",
    "web.de",
    "mail.com",
    "yandex.ru",
    "yandex.com",
    "mail.ru",
    "qq.com",
    "163.com",
    "126.com",
    "zoho.com",
    "fastmail.com",
    "tutanota.com",
    "tuta.io",
    "hey.com",
    "rediffmail.com",
];

/// The organisation domain to fetch a logo for, from an address:
/// `noreply@mail.github.com` → `github.com`, `x@bbc.co.uk` → `bbc.co.uk`.
/// `None` for personal providers and unusable addresses.
pub fn domain_for(email: &str) -> Option<String> {
    let host = email.rsplit_once('@')?.1.trim().trim_end_matches('.');
    let host = host.to_ascii_lowercase();
    if host.is_empty()
        || !host.contains('.')
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return None;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let n = labels.len();
    // Country domains with a second level (co.uk, com.au, co.in, …).
    let second_level = n >= 3
        && labels[n - 1].len() == 2
        && matches!(
            labels[n - 2],
            "co" | "com" | "org" | "net" | "ac" | "gov" | "edu" | "ne" | "or"
        );
    let keep = if second_level { 3 } else { 2 };
    let domain = labels[n.saturating_sub(keep)..].join(".");
    if PERSONAL.contains(&domain.as_str()) || PERSONAL.contains(&host.as_str()) {
        return None;
    }
    Some(domain)
}

/// A logo as RGBA pixels, `SIZE`×`SIZE`.
pub type Pixels = Vec<u8>;

fn cache_dir() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("cosmic-mail").join("logos"))
}

/// The cached logo, `Some(None)` for a recent miss, `None` when unknown.
fn cached(domain: &str) -> Option<Option<Pixels>> {
    let dir = cache_dir()?;
    if let Ok(bytes) = std::fs::read(dir.join(format!("{domain}.png"))) {
        return Some(decode(&bytes));
    }
    let miss = dir.join(format!("{domain}.none"));
    let age = std::fs::metadata(&miss)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())?;
    (age < RETRY_MISSES_AFTER).then_some(None)
}

fn remember(domain: &str, logo: Option<&image::RgbaImage>) {
    let Some(dir) = cache_dir() else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let result = match logo {
        Some(img) => img
            .save_with_format(dir.join(format!("{domain}.png")), image::ImageFormat::Png)
            .map_err(|e| e.to_string()),
        None => std::fs::write(dir.join(format!("{domain}.none")), b"").map_err(|e| e.to_string()),
    };
    if let Err(e) = result {
        tracing::debug!(domain, "could not cache logo: {e}");
    }
}

/// Decodes and squares an icon to `SIZE`×`SIZE` RGBA. Tiny icons (16 px
/// favicons) look blurry scaled up, so anything under 32 px is refused.
fn normalize(bytes: &[u8]) -> Option<image::RgbaImage> {
    let img = image::load_from_memory(bytes).ok()?;
    if img.width() < 32 || img.height() < 32 {
        return None;
    }
    Some(
        img.resize_to_fill(SIZE, SIZE, image::imageops::FilterType::Lanczos3)
            .to_rgba8(),
    )
}

fn decode(bytes: &[u8]) -> Option<Pixels> {
    normalize(bytes).map(image::RgbaImage::into_raw)
}

/// The logo for `domain`, from the disk cache or the sender's website.
pub async fn load(domain: String) -> Option<Pixels> {
    if let Some(hit) = cached(&domain) {
        return hit;
    }
    let client = mail_core::http::client()?;
    let candidates = [
        format!("https://{domain}/apple-touch-icon.png"),
        format!("https://www.{domain}/apple-touch-icon.png"),
        format!("https://{domain}/favicon.ico"),
        format!("https://www.{domain}/favicon.ico"),
    ];
    for url in candidates {
        let Ok(response) = client.get(&url).send().await else {
            continue;
        };
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|n| n as usize > MAX_BYTES)
        {
            continue;
        }
        let Ok(bytes) = response.bytes().await else {
            continue;
        };
        if bytes.len() > MAX_BYTES {
            continue;
        }
        if let Some(img) = normalize(&bytes) {
            tracing::debug!(domain, "logo downloaded");
            remember(&domain, Some(&img));
            return Some(img.into_raw());
        }
    }
    tracing::debug!(domain, "no logo found");
    remember(&domain, None);
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn organisation_domains() {
        assert_eq!(
            domain_for("noreply@mail.github.com").as_deref(),
            Some("github.com")
        );
        assert_eq!(domain_for("news@bbc.co.uk").as_deref(), Some("bbc.co.uk"));
        assert_eq!(
            domain_for("a@shop.example.com.au").as_deref(),
            Some("example.com.au")
        );
        assert_eq!(domain_for("friend@gmail.com"), None);
        assert_eq!(domain_for("me@eu.mail.proton.me"), None);
        assert_eq!(domain_for("broken"), None);
        assert_eq!(domain_for("x@localhost"), None);
    }

    #[test]
    fn icons_are_squared_and_tiny_ones_refused() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(120, 80, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let pixels = decode(&png).unwrap();
        assert_eq!(pixels.len(), (SIZE * SIZE * 4) as usize);

        let mut tiny = Vec::new();
        image::RgbaImage::new(16, 16)
            .write_to(
                &mut std::io::Cursor::new(&mut tiny),
                image::ImageFormat::Png,
            )
            .unwrap();
        assert!(decode(&tiny).is_none());
    }

    /// Network access; run with `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn downloads_a_real_logo() {
        let pixels = load("github.com".into())
            .await
            .expect("github.com has an icon");
        assert_eq!(pixels.len(), (SIZE * SIZE * 4) as usize);
    }
}
