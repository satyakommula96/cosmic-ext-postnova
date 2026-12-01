//! Developer tool: how many cached messages offer each unsubscribe method.
fn main() {
    let conn = rusqlite::Connection::open(mail_core::service::default_db_path()).unwrap();
    let mut stmt = conn.prepare("SELECT message_id, raw FROM bodies").unwrap();
    let rows: Vec<(i64, Vec<u8>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let (mut one, mut mail, mut web) = (0, 0, 0);
    for (id, raw) in &rows {
        match mail_core::parse::body(*id, raw).unsubscribe {
            Some(mail_core::models::Unsubscribe::OneClick(_)) => one += 1,
            Some(mail_core::models::Unsubscribe::Mail(_)) => mail += 1,
            Some(mail_core::models::Unsubscribe::Web(_)) => web += 1,
            None => {}
        }
    }
    println!(
        "{} bodies: one-click {one}, email {mail}, web-only {web}",
        rows.len()
    );
}
