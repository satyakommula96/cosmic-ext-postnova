// SPDX-License-Identifier: GPL-3.0-only

//! Changes to the email's HTML before it is parsed.

use super::*;

/// Wraps emoji in the text of `html` (not in tags, styles or scripts) in a
/// span that asks for [`EMOJI_FONTS`].
pub(crate) fn color_emoji(html: &str) -> String {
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
