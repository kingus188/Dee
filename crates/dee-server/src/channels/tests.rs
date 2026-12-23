use super::*;

#[tokio::test]
async fn offline_never_loads_a_configured_account_or_legacy_cache() {
    let path = Path::new("nonexistent-account-in-offline-test.json");
    let local = std::sync::Mutex::new(Connection::open_in_memory().unwrap());
    let store = Store {
        local: &local,
        legacy: path,
    };
    let call = |route| read(route, "", true, Some(path), &store);
    let chats = call("/api/teams/conversations").await.unwrap();
    assert_eq!(chats["available"], false);
    assert_eq!(chats["canSend"], false);
    assert_eq!(chats["items"], json!([]));
    assert_eq!(
        call("/api/teams/conversations/messages")
            .await
            .unwrap_err()
            .0,
        503
    );
}

#[test]
fn disconnected_mailbox_cannot_be_reactivated_by_account_file() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        r#"CREATE TABLE outlook_state(id INTEGER,value TEXT);
        INSERT INTO outlook_state VALUES(1,'{"settings":{"enabled":false}}');"#,
    )
    .unwrap();
    assert_eq!(mail::allowed(Some(&db), &json!({})).unwrap_err().0, 403);
}
