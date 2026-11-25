//! Developer tool: stats on how cached bodies parse (no content printed).
//! `cargo run -p mail-core --example inspect_bodies`
fn main() {
    let path = mail_core::service::default_db_path();
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT message_id, raw FROM bodies ORDER BY message_id DESC LIMIT 300")
        .unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))
        .unwrap();
    for row in rows {
        let (id, raw) = row.unwrap();
        let body = mail_core::parse::body(id, &raw);
        let has_html_header = String::from_utf8_lossy(&raw)
            .to_ascii_lowercase()
            .contains("text/html");
        let blocks = body
            .html
            .as_deref()
            .map(mail_core::document::from_html)
            .unwrap_or_default();
        println!(
            "id={id:5} raw={:7} html_part_in_raw={has_html_header:5} parsed_html={:7} text={:6} blocks={}",
            raw.len(),
            body.html.as_ref().map_or(0, String::len),
            body.text.len(),
            blocks.len()
        );
    }
}
