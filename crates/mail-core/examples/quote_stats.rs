//! Developer tool: how many cached HTML replies have strippable quoted
//! history, and how much smaller they get (counts only).
fn main() {
    let conn = rusqlite::Connection::open(mail_core::service::default_db_path()).unwrap();
    let mut stmt = conn.prepare("SELECT message_id, raw FROM bodies").unwrap();
    let rows: Vec<(i64, Vec<u8>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let (mut html, mut stripped, mut before, mut after) = (0, 0, 0usize, 0usize);
    for (id, raw) in rows {
        let body = mail_core::parse::body(id, &raw);
        let Some(h) = body.html else { continue };
        html += 1;
        if let Some(s) = mail_core::document::strip_quoted_html(&h) {
            stripped += 1;
            before += mail_core::document::from_html(&h).len();
            after += mail_core::document::from_html(&s).len();
        }
    }
    println!("html bodies {html}, with quoted history {stripped}, blocks {before} -> {after}");
}
