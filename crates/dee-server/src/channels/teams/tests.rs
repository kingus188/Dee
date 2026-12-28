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
