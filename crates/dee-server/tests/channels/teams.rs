use super::*;
use rusqlite::{Connection, params};

#[tokio::test]
async fn offline_screenshot_requires_auth_valid_mime_and_visible_source() {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("dee.sqlite")).unwrap();
    let id = "a".repeat(64);
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\0";
    db.execute_batch(
        "CREATE TABLE teams_archive_media(
           id TEXT PRIMARY KEY,chat_id TEXT,message_id TEXT,source TEXT,name TEXT,kind TEXT,
           url TEXT,mime TEXT,bytes BLOB,status TEXT,error TEXT,attempts INTEGER,retry_at INTEGER);
         CREATE TABLE teams_archive_messages(chat_id TEXT,id TEXT,created_at TEXT,value TEXT);
         INSERT INTO teams_archive_messages VALUES('chat','message','2026-11-01','{}');",
    )
    .unwrap();
    db.execute(
        "INSERT INTO teams_archive_media(id,chat_id,message_id,name,kind,mime,bytes,status)
         VALUES(?,'chat','message','screenshot','image','image/png',?,'ready')",
        params![id, png.as_slice()],
    )
    .unwrap();
    drop(db);

    let app = Server::start(dir.path(), &Uuid::new_v4().to_string(), &[]).await;
    let path = format!("/api/teams/media/{id}");
    response(app.client.get(app.url(&path)), 401).await;
    let image = response(app.get(&path), 200).await;
    assert_eq!(image.headers()["content-type"], "image/png");
    assert!(
        image.headers()["cache-control"]
            .to_str()
            .unwrap()
            .contains("private")
    );
    assert_eq!(image.bytes().await.unwrap().as_ref(), png);

    let db = Connection::open(dir.path().join("dee.sqlite")).unwrap();
    db.execute("UPDATE teams_archive_media SET mime='image/jpeg'", [])
        .unwrap();
    response(app.get(&path), 404).await;
    db.execute("UPDATE teams_archive_media SET mime='image/png'", [])
        .unwrap();
    response(app.get(&path), 200).await;
    db.execute(
        "UPDATE teams_archive_messages SET value=json_object('deletedDateTime','2026-12-01')",
        [],
    )
    .unwrap();
    response(app.get(&path), 404).await;
    db.execute("UPDATE teams_archive_messages SET value='{}'", [])
        .unwrap();
    response(app.get(&path), 200).await;
    db.execute(
        "INSERT INTO source_message_revocations VALUES('teams:chat','chat:message','2026-12-01')",
        [],
    )
    .unwrap();
    response(app.get(&path), 404).await;
    let missing = format!("/api/teams/media/{}", "0".repeat(64));
    let error = response(app.get(&missing), 404).await.text().await.unwrap();
    for private in [
        "agent.sqlite",
        "dee.sqlite",
        "/tmp/",
        dir.path().to_str().unwrap(),
    ] {
        assert!(!error.contains(private));
    }
    app.stop().await;
}
